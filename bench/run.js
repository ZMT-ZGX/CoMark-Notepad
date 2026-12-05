'use strict';

/**
 * Performance harness — measures the hot paths against a REAL server.
 *
 *   npm run bench            # full run (~1 min)
 *   npm run bench -- --quick # fewer iterations, smaller corpus
 *
 * Why this exists: every performance claim used to rest on code reading. This
 * turns the hot paths into numbers that can be compared before/after a change:
 *
 *   boot       spawn → listening (includes the boot-time FTS / file-ref rebuild)
 *   patch      WS keystroke round-trip (client diff + server apply + commit + ack)
 *              at three body sizes; RTT is split from the client-side diff cost
 *   revision   patch latency when a revision snapshot fires on every write
 *   fanout     one sender, many receivers on the same pad (broadcast cost)
 *   state      GET /api/state — every client re-pulls it on each pad event
 *   search     FTS5 MATCH path and the short-token LIKE path
 *
 * Method: same spawn shape as tests/helpers.js (tsx + temp DATA_DIR + ephemeral
 * port). The corpus is seeded straight into SQLite while the server is stopped —
 * the HTTP write limiters (60/min) make seeding through the API impractical, and
 * the rows produced are identical. Deterministic inputs (seeded LCG) so two runs
 * on the same machine are comparable.
 *
 * Invariants the harness must respect (each one bit an earlier version):
 *  - one pad per scenario: a reused pad turns the next scenario's first patch
 *    into a duplicate operationId, which is acked WITHOUT being applied;
 *  - operationIds carry a per-process nonce (seq restarts at 1 per socket);
 *  - bodies stay under the 100k-char pad cap or the server nacks the seed;
 *  - the client starts from GET /api/pads/:id, never an assumed version.
 *
 * NOT a test: nothing here gates CI, because absolute numbers are
 * machine-dependent. Compare runs on one machine, not absolutes.
 */

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const { spawn, execFileSync } = require('node:child_process');
const WebSocket = require('ws');
const DiffMatchPatch = require('diff-match-patch');

const PROJECT_DIR = path.resolve(__dirname, '..');
const QUICK = process.argv.includes('--quick');
const RUN_ID = crypto.randomBytes(4).toString('hex');

const PADS_OWNED = 10; // pads the measured user can see
const PADS_OTHER = 40; // pads owned by someone else (invisible to the measured user)
const FILES = QUICK ? 2000 : 10000;
const PATCH_ITERS = QUICK ? 60 : 200;
// 90KB ≈ 92k chars: the largest body that fits the 100k-char pad cap.
const BODY_SIZES_KB = [1, 10, 90];
const FANOUT_RECEIVERS = QUICK ? 8 : 24;
const FANOUT_PATCHES = QUICK ? 40 : 150;
const STATE_ITERS = QUICK ? 40 : 120;
const SEARCH_ITERS = QUICK ? 30 : 80;

// ── Deterministic corpus ───────────────────────────────────────────
function lcg(seed) {
  let s = seed >>> 0;
  return () => ((s = (Math.imul(s, 1664525) + 1013904223) >>> 0) / 4294967296);
}

const LOREM =
  'Lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor ' +
  'incididunt ut labore et dolore magna aliqua ut enim ad minim veniam quis nostrud. ';

/** ~`bytes` of ASCII text, numbered so every pad has distinct content. */
function body(bytes, salt) {
  const lines = [];
  let size = 0;
  for (let i = 0; size < bytes; i++) {
    const line = `${LOREM}#${salt}:${i}\n`;
    lines.push(line);
    size += line.length;
  }
  return lines.join('');
}

// ── Server lifecycle ───────────────────────────────────────────────
function serverPid(tsxPid) {
  try {
    return Number(execFileSync('pgrep', ['-P', String(tsxPid)]).toString().trim().split('\n')[0]) || null;
  } catch {
    return null;
  }
}

function rssMb(pid) {
  if (!pid) return null;
  try {
    return Math.round(Number(execFileSync('ps', ['-o', 'rss=', '-p', String(pid)]).toString()) / 1024);
  } catch {
    return null;
  }
}

function startServer(dataDir, env = {}) {
  return new Promise((resolve, reject) => {
    const t0 = performance.now();
    const child = spawn(process.execPath, [require.resolve('tsx/cli'), 'src/server.ts'], {
      cwd: PROJECT_DIR,
      env: {
        ...process.env,
        PORT: '0',
        DATA_DIR: dataDir,
        // (LOG_LEVEL stays at info: the boot line carrying the ephemeral port
        // is what the harness waits for.)
        //
        // The harness is a scripted client by definition — lift the per-client
        // ceilings so a measurement never ends in an artificial 4001 close.
        MAX_WS_PATCHES_PER_WINDOW: '1000000',
        MAX_WS_CONNECTIONS_PER_IP: '500',
        ...env,
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let out = '';
    let settled = false;
    const timer = setTimeout(() => {
      if (settled) return;
      settled = true;
      child.kill('SIGKILL');
      reject(new Error(`boot timeout\n${out}`));
    }, 30000);
    child.stdout.on('data', (chunk) => {
      out += chunk;
      const match = out.match(/Local:\s+http:\/\/localhost:(\d+)/);
      if (match && !settled) {
        settled = true;
        clearTimeout(timer);
        const port = Number(match[1]);
        resolve({
          pid: serverPid(child.pid),
          port,
          baseUrl: `http://127.0.0.1:${port}`,
          bootMs: performance.now() - t0,
          child,
        });
      }
    });
    child.stderr.on('data', (chunk) => (out += chunk));
    child.on('exit', (code, signal) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      reject(new Error(`server exited early (code ${code}, signal ${signal})\n${out}`));
    });
  });
}

function stopServer(server) {
  const { child, pid } = server;
  return new Promise((resolve) => {
    if (child.exitCode !== null) return resolve();
    // Signal the real server process, not only the tsx wrapper around it, and
    // wait for the wrapper to go away so the next boot never overlaps a drain.
    try {
      if (pid) process.kill(pid, 'SIGINT');
      child.kill('SIGINT');
    } catch {}
    const hard = setTimeout(() => child.kill('SIGKILL'), 8000);
    child.once('exit', () => {
      clearTimeout(hard);
      resolve();
    });
  });
}

// ── HTTP / WS clients ──────────────────────────────────────────────
async function api(baseUrl, method, pathname, { cookie, body } = {}) {
  const res = await fetch(`${baseUrl}${pathname}`, {
    method,
    headers: {
      Origin: baseUrl,
      ...(cookie ? { Cookie: cookie } : {}),
      ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
  });
  return { status: res.status, body: await res.json(), headers: res.headers };
}

async function register(baseUrl) {
  const res = await api(baseUrl, 'POST', '/api/auth/register', { body: {} });
  const token = /session_token=([^;]+)/.exec(res.headers.get('set-cookie') || '')?.[1];
  if (!token) throw new Error(`register failed: ${JSON.stringify(res.body)}`);
  return { cookie: `session_token=${token}`, code: res.body.code };
}

/** The real client's load path: body + current version from the HTTP endpoint. */
async function loadPad(baseUrl, cookie, padId) {
  const res = await api(baseUrl, 'GET', `/api/pads/${padId}`, { cookie });
  if (res.status !== 200) throw new Error(`loadPad ${padId}: HTTP ${res.status}`);
  return { text: res.body.text, version: res.body.textVersion };
}

function openWs(server, cookie, padId) {
  return new Promise((resolve, reject) => {
    const ws = new WebSocket(`ws://127.0.0.1:${server.port}/?pad=${padId}`, {
      headers: { Origin: server.baseUrl, Cookie: cookie },
    });
    ws.benchSeq = 0;
    ws.benchPending = new Map();
    ws.benchFrames = [];
    ws.benchUpdates = 0; // full-body `text-update` frames received
    const fail = (err) => reject(err);
    ws.once('error', fail);
    ws.on('message', (raw) => {
      let msg;
      try {
        msg = JSON.parse(raw);
      } catch {
        return;
      }
      if (msg.type === 'hello') {
        ws.removeListener('error', fail);
        ws.on('error', () => {});
        return resolve(ws);
      }
      if (msg.type === 'patch-ack') {
        ws.benchPending.get(msg.seq)?.resolve(msg);
        ws.benchPending.delete(msg.seq);
      } else if (msg.type === 'patch') {
        ws.benchFrames.push(msg);
      } else if (msg.type === 'text-update') {
        ws.benchUpdates += 1;
      } else if (msg.type === 'patch-nack') {
        // The nack frame carries no seq; the harness keeps exactly one op in
        // flight per socket, so the pending entry IS the rejected one.
        const pending = ws.benchPending.values().next().value;
        ws.benchPending.clear();
        pending?.reject(new Error(`nack: ${msg.reason} (server v${msg.textVersion})`));
      }
    });
  });
}

/**
 * Send ONE patch and await its ack. `state.version` must hold the server's
 * current textVersion (mandatory baseVersion); it is advanced on ack.
 */
function sendPatch(ws, dmp, padId, state, nextText) {
  const t0 = performance.now();
  const patchText = dmp.patch_toText(dmp.patch_make(state.text, nextText));
  const diffMs = performance.now() - t0;
  const seq = ++ws.benchSeq;
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      ws.benchPending.delete(seq);
      reject(new Error(`ack timeout (seq ${seq}, pad ${padId})`));
    }, 20000);
    const sentAt = performance.now();
    ws.benchPending.set(seq, {
      resolve: (msg) => {
        clearTimeout(timer);
        state.text = nextText;
        state.version = msg.textVersion;
        resolve({ rttMs: performance.now() - sentAt, diffMs, patchChars: patchText.length });
      },
      reject: (err) => {
        clearTimeout(timer);
        reject(err);
      },
    });
    ws.send(
      JSON.stringify({
        type: 'patch',
        padId,
        data: patchText,
        seq,
        operationId: `bench:${RUN_ID}:${padId}:${seq}`,
        baseVersion: state.version,
      })
    );
  });
}

/** Insert a short ASCII token at a seeded pseudo-random offset. */
function mutate(text, rand, i) {
  const at = Math.floor(rand() * (text.length - 1)) + 1;
  return `${text.slice(0, at)} w${i} ${text.slice(at)}`;
}

// ── Seeding (server stopped) ───────────────────────────────────────
function seed(dataDir, ownerA, ownerB) {
  const Database = require('better-sqlite3');
  const db = new Database(path.join(dataDir, 'store.db'));
  const now = Date.now();
  const rand = lcg(20261204);
  const padIds = { owned: [], other: [], sized: {}, revision: 0, fanout: 0 };
  const insPad = db.prepare(
    'INSERT INTO pads (text, text_version, password, created_at, owner_user_id, creator_code) VALUES (?, 1, NULL, ?, ?, ?)'
  );
  db.transaction(() => {
    db.prepare('INSERT OR IGNORE INTO users (code, created_at, display_name) VALUES (?, ?, ?)').run(
      ownerB,
      now,
      'bench-other'
    );
    for (let i = 0; i < PADS_OWNED + PADS_OTHER; i++) {
      const owned = i < PADS_OWNED;
      const owner = owned ? ownerA : ownerB;
      // "needle<i>x" exists in exactly one pad → a precise FTS hit.
      const r = insPad.run(`needle${i}x 架构 ${body(10 * 1024, i)}`, now - i * 1000, owner, owner);
      padIds[owned ? 'owned' : 'other'].push(Number(r.lastInsertRowid));
    }
    // One dedicated pad per driven scenario (see the invariants in the header).
    for (const kb of BODY_SIZES_KB) {
      padIds.sized[kb] = Number(insPad.run(body(kb * 1024, kb), now, ownerA, ownerA).lastInsertRowid);
    }
    padIds.revision = Number(insPad.run(body(90 * 1024, 90), now, ownerA, ownerA).lastInsertRowid);
    padIds.fanout = Number(insPad.run(body(10 * 1024, 10), now, ownerA, ownerA).lastInsertRowid);

    const insFile = db.prepare(
      'INSERT INTO files (id, filename, original_name, size, mime_type, created_at, owner_user_id, pad_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?)'
    );
    const pick = (list) => list[Math.floor(rand() * list.length)];
    for (let i = 0; i < FILES; i++) {
      // 20% of files hang off the measured user's pads; the rest are invisible.
      const owned = i % 5 === 0;
      const id = `benchfile${i}`;
      insFile.run(
        id,
        id,
        `${id}.bin`,
        1024 + i,
        'application/octet-stream',
        now - i * 1000,
        owned ? ownerA : ownerB,
        pick(owned ? padIds.owned : padIds.other)
      );
    }
  })();
  db.close();
  return padIds;
}

// ── Stats ──────────────────────────────────────────────────────────
function stats(values) {
  const s = [...values].sort((a, b) => a - b);
  const q = (p) => s[Math.min(s.length - 1, Math.floor(p * s.length))];
  return {
    n: s.length,
    p50: q(0.5),
    p95: q(0.95),
    p99: q(0.99),
    max: s[s.length - 1],
    mean: s.reduce((a, b) => a + b, 0) / s.length,
  };
}

function fileMb(file) {
  try {
    return fs.statSync(file).size / 1048576;
  } catch {
    return 0;
  }
}

const fmt = (ms) => (ms >= 100 ? ms.toFixed(0) : ms.toFixed(2)).padStart(7);
const rows = [];
function report(name, label, st, note = '') {
  rows.push({ name, label, ...st, note });
  console.log(
    `${name.padEnd(10)} ${label.padEnd(34)} p50${fmt(st.p50)}  p95${fmt(st.p95)}  p99${fmt(
      st.p99
    )}  max${fmt(st.max)} ms${note ? `   ${note}` : ''}`
  );
}

// ── Scenarios ──────────────────────────────────────────────────────
async function patchScenario(server, cookie, padId, iters) {
  const ws = await openWs(server, cookie, padId);
  const dmp = new DiffMatchPatch();
  const rand = lcg(padId);
  const state = await loadPad(server.baseUrl, cookie, padId);
  const rtt = [];
  const diff = [];
  let patchChars = 0;
  for (let i = 0; i < iters; i++) {
    const r = await sendPatch(ws, dmp, padId, state, mutate(state.text, rand, i));
    rtt.push(r.rttMs);
    diff.push(r.diffMs);
    patchChars += r.patchChars;
  }
  ws.close();
  return { rtt: stats(rtt), diff: stats(diff), avgPatchChars: Math.round(patchChars / iters) };
}

async function main() {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'comark-bench-'));
  let server = null;
  try {
    // Boot #1 creates the schema; the corpus is seeded while it is stopped.
    server = await startServer(dataDir);
    const user = await register(server.baseUrl);
    const other = await register(server.baseUrl);
    const { bootMs: emptyBootMs, pid: emptyPid } = server;
    console.log(`empty corpus boot: ${emptyBootMs.toFixed(0)} ms, rss ${rssMb(emptyPid)} MB`);
    await stopServer(server);
    server = null;

    const padIds = seed(dataDir, user.code, other.code);

    // Boot #2 measures the derived-index rebuild over the seeded corpus.
    server = await startServer(dataDir);
    report('boot', 'spawn → listen (seeded corpus)', { n: 1, p50: server.bootMs, p95: server.bootMs, p99: server.bootMs, max: server.bootMs, mean: server.bootMs }, `(rss ${rssMb(server.pid)} MB)`);

    // ── patch ──
    for (const kb of BODY_SIZES_KB) {
      const r = await patchScenario(server, user.cookie, padIds.sized[kb], PATCH_ITERS);
      report(
        'patch',
        `${kb}KB body · ${PATCH_ITERS} keystrokes`,
        r.rtt,
        `(client diff p95 ${r.diff.p95.toFixed(2)} ms, avg patch ${r.avgPatchChars} chars)`
      );
    }
    console.log(
      `           after ${PATCH_ITERS * BODY_SIZES_KB.length} keystrokes: store.db ${fileMb(
        path.join(dataDir, 'store.db')
      ).toFixed(2)} MB, wal ${fileMb(path.join(dataDir, 'store.db-wal')).toFixed(2)} MB`
    );

    // ── revision snapshot on every write ──
    await stopServer(server);
    server = await startServer(dataDir, {
      REVISION_MAX_VERSION_GAP: '1',
      REVISION_SNAPSHOT_INTERVAL_MS: '99999999',
    });
    {
      const iters = QUICK ? 40 : 100;
      const r = await patchScenario(server, user.cookie, padIds.revision, iters);
      report('revision', `90KB · snapshot on every write`, r.rtt, `(compare: patch 90KB above)`);
    }

    // ── fanout ──
    {
      const padId = padIds.fanout;
      const receivers = [];
      for (let i = 0; i < FANOUT_RECEIVERS; i++) {
        receivers.push(await openWs(server, user.cookie, padId));
      }
      const sender = await openWs(server, user.cookie, padId);
      const dmp = new DiffMatchPatch();
      const rand = lcg(4242);
      const state = await loadPad(server.baseUrl, user.cookie, padId);
      const rtt = [];
      for (let i = 0; i < FANOUT_PATCHES; i++) {
        rtt.push((await sendPatch(sender, dmp, padId, state, mutate(state.text, rand, i))).rttMs);
      }
      const ackedAt = performance.now();
      const delivered = await Promise.race([
        Promise.all(
          receivers.map(
            (ws) =>
              new Promise((resolve) => {
                const check = () => ws.benchFrames.length >= FANOUT_PATCHES && resolve();
                check();
                ws.on('message', check);
              })
          )
        ),
        new Promise((resolve) => setTimeout(() => resolve('timeout'), 10000)),
      ]);
      report(
        'fanout',
        `${FANOUT_RECEIVERS} receivers · ${FANOUT_PATCHES} patches`,
        stats(rtt),
        `(all delivered +${(performance.now() - ackedAt).toFixed(1)} ms after last ack${delivered === 'timeout' ? ' — TIMEOUT' : ''})`
      );
      sender.close();
      receivers.forEach((ws) => ws.close());
    }

    // ── fanout, large frames ──
    // The small-frame case above is the per-keystroke path. This is the other
    // broadcast shape: a full-body `text-update` (HTTP full-text write or a
    // revision rollback) pushes the whole document to every peer at once.
    {
      const padId = padIds.fanout;
      const receivers = [];
      for (let i = 0; i < FANOUT_RECEIVERS; i++) {
        receivers.push(await openWs(server, user.cookie, padId));
      }
      let version = (await loadPad(server.baseUrl, user.cookie, padId)).version;
      const iters = QUICK ? 5 : 20;
      const samples = [];
      for (let i = 0; i < iters; i++) {
        const before = receivers.map((ws) => ws.benchUpdates);
        const t0 = performance.now();
        // HTTP PUT is rate-limited to 60/min per IP — stay well under it.
        const put = await api(server.baseUrl, 'PUT', `/api/pads/${padId}/text`, {
          cookie: user.cookie,
          body: { text: body(90 * 1024, 700 + i), baseVersion: version },
        });
        if (put.status !== 200) throw new Error(`PUT failed: ${JSON.stringify(put.body)}`);
        version = put.body.textVersion;
        await Promise.all(
          receivers.map(
            (ws, k) =>
              new Promise((resolve, reject) => {
                const timer = setTimeout(
                  () => reject(new Error('text-update delivery timeout')),
                  10000
                );
                const check = () => {
                  if (ws.benchUpdates <= before[k]) return;
                  clearTimeout(timer);
                  ws.off('message', check);
                  resolve();
                };
                ws.on('message', check);
                check();
              })
          )
        );
        samples.push(performance.now() - t0);
      }
      report(
        'fanout',
        `${FANOUT_RECEIVERS} receivers · 90KB text-update ×${iters}`,
        stats(samples),
        '(HTTP PUT → every peer)'
      );
      receivers.forEach((ws) => ws.close());
    }

    // ── state ──
    {
      const times = [];
      for (let i = 0; i < STATE_ITERS; i++) {
        const t0 = performance.now();
        const res = await api(server.baseUrl, 'GET', '/api/state', { cookie: user.cookie });
        times.push(performance.now() - t0);
        if (i === 0) {
          console.log(
            `           /api/state payload: ${res.body.pads.length} pads, ${res.body.files.length} files of ${FILES} rows`
          );
        }
      }
      report('state', `GET /api/state ×${STATE_ITERS}`, stats(times), `(${FILES} file rows)`);
    }

    // ── search ──
    for (const [label, q, iters] of [
      ['MATCH: "needle7x"', 'needle7x', SEARCH_ITERS],
      ['LIKE path: "架构"', '架构', Math.max(20, SEARCH_ITERS / 2)],
    ]) {
      const times = [];
      for (let i = 0; i < iters; i++) {
        const t0 = performance.now();
        const res = await api(server.baseUrl, 'GET', `/api/search?q=${encodeURIComponent(q)}`, {
          cookie: user.cookie,
        });
        times.push(performance.now() - t0);
        if (i === 0) console.log(`           ${label}: ${res.body.results.length} results`);
      }
      report('search', `${label} ×${iters}`, stats(times));
    }

    console.log(`server rss at end: ${rssMb(server.pid)} MB`);
    fs.writeFileSync(
      path.join(__dirname, 'last-run.json'),
      JSON.stringify({ timestamp: new Date().toISOString(), quick: QUICK, files: FILES, rows }, null, 2)
    );
  } finally {
    if (server) await stopServer(server);
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
