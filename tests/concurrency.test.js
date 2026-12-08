'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const { setTimeout: delay } = require('node:timers/promises');
const WebSocket = require('ws');
const DiffMatchPatch = require('diff-match-patch');

const { installOriginFetch, spawnServer, stopServer } = require('./helpers');

installOriginFetch();

async function createPad(baseUrl) {
  const res = await fetch(`${baseUrl}/api/pads`, {
    method: 'POST',
    headers: { Origin: baseUrl },
  });
  assert.equal(res.status, 200);
  return (await res.json()).id;
}

function getPad(baseUrl, id) {
  return fetch(`${baseUrl}/api/pads/${id}`).then((r) => r.json());
}

function putText(baseUrl, id, body) {
  return fetch(`${baseUrl}/api/pads/${id}/text`, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json', Origin: baseUrl },
    body: JSON.stringify(body),
  });
}

function makePatch(oldText, newText) {
  const dmp = new DiffMatchPatch();
  return dmp.patch_toText(dmp.patch_make(oldText, newText));
}

function createClient(wsUrl, padId) {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(`${wsUrl}/?pad=${padId}`);
    const messages = [];
    socket.on('message', (raw) => messages.push(JSON.parse(String(raw))));
    socket.once('open', () => resolve({ socket, messages, wsId: null, padId, drain() { messages.length = 0; } }));
    socket.once('error', reject);
  });
}

async function waitForMessage(client, predicate, timeout = 2000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const index = client.messages.findIndex(predicate);
    if (index >= 0) {
      const [message] = client.messages.splice(index, 1);
      if (message.type === 'hello') client.wsId = message.wsId;
      return message;
    }
    await delay(10);
  }
  throw new Error('Timed out waiting for message');
}

async function closeClient(client) {
  await new Promise((resolve) => {
    if (client.socket.readyState === WebSocket.CLOSED) return resolve();
    client.socket.once('close', resolve);
    client.socket.close();
  });
}

test('WS handshake without an Origin header is rejected by default', async () => {
  const server = await spawnServer({ WS_ALLOW_NO_ORIGIN: 'false' }, { label: 'conc-no-origin' });
  try {
    await createPad(server.baseUrl);
    const code = await new Promise((resolve) => {
      const socket = new WebSocket(`${server.wsUrl}/?pad=1`);
      let opened = false;
      const timer = setTimeout(() => resolve(opened ? -1 : -2), 3000);
      socket.once('open', () => { opened = true; });
      socket.once('close', (c) => { clearTimeout(timer); resolve(c); });
      socket.once('error', () => { clearTimeout(timer); resolve(-2); });
    });
    assert.equal(code, 4400);
  } finally {
    await stopServer(server);
  }
});

test.describe('mandatory baseVersion and operationId dedup (WS_ALLOW_NO_ORIGIN=true)', () => {
  let server;

  test.before(async () => {
    server = await spawnServer({ WS_ALLOW_NO_ORIGIN: 'true' }, { label: 'conc' });
  });

  test.after(async () => {
    if (server) await stopServer(server);
  });

  test('WS enforces baseVersion, deduplicates retried operationId, and allows opt-in no-Origin', async () => {
    const padA = await createPad(server.baseUrl);
    await putText(server.baseUrl, padA, { text: 'Hello', baseVersion: 0 });
    const clientA = await createClient(server.wsUrl, padA);
    const hello = await waitForMessage(clientA, (m) => m.type === 'hello');
    assert.ok(hello.wsId, 'opted-in scripted clients must still be admitted');
    clientA.drain();

    const beforeA = await getPad(server.baseUrl, padA);
    clientA.socket.send(
      JSON.stringify({
        type: 'patch',
        padId: padA,
        data: makePatch('Hello', 'Hello World'),
        baseVersion: beforeA.textVersion,
      })
    );
    const accepted = await waitForMessage(clientA, (m) => m.type === 'patch-ack' || m.type === 'patch-nack');
    assert.equal(accepted.type, 'patch-ack');
    assert.equal((await getPad(server.baseUrl, padA)).text, 'Hello World');

    clientA.socket.send(
      JSON.stringify({
        type: 'patch',
        padId: padA,
        data: makePatch('Hello', 'CLOBBERED'),
      })
    );
    const nack = await waitForMessage(clientA, (m) => m.type === 'patch-ack' || m.type === 'patch-nack');
    assert.equal(nack.type, 'patch-nack');
    assert.equal(nack.reason, 'missing_base_version');
    const afterA = await getPad(server.baseUrl, padA);
    assert.equal(afterA.text, 'Hello World');
    assert.ok(!afterA.text.includes('CLOBBERED'));
    await closeClient(clientA);

    const padB = await createPad(server.baseUrl);
    await putText(server.baseUrl, padB, { text: 'Hello', baseVersion: 0 });
    const clientB = await createClient(server.wsUrl, padB);
    await waitForMessage(clientB, (m) => m.type === 'hello');
    clientB.drain();

    const beforeB = await getPad(server.baseUrl, padB);
    const frame = JSON.stringify({
      type: 'patch',
      padId: padB,
      data: makePatch('Hello', 'Hello World'),
      baseVersion: beforeB.textVersion,
      operationId: 'op-dedup-regression',
    });
    clientB.socket.send(frame);
    assert.equal((await waitForMessage(clientB, (m) => m.type === 'patch-ack' || m.type === 'patch-nack')).type, 'patch-ack');
    clientB.socket.send(frame);
    assert.equal((await waitForMessage(clientB, (m) => m.type === 'patch-ack' || m.type === 'patch-nack')).type, 'patch-ack');

    const afterB = await getPad(server.baseUrl, padB);
    assert.equal(afterB.text, 'Hello World');
    assert.equal(afterB.textVersion, beforeB.textVersion + 1);
    await closeClient(clientB);
  });

  test('HTTP full-text write without baseVersion must conflict, not overwrite', async () => {
    const padId = await createPad(server.baseUrl);
    await putText(server.baseUrl, padId, { text: 'Hello', baseVersion: 0 });
    const before = await getPad(server.baseUrl, padId);

    const good = await putText(server.baseUrl, padId, {
      text: 'Hello World',
      baseVersion: before.textVersion,
    });
    assert.equal(good.status, 200);

    const bad = await putText(server.baseUrl, padId, { text: 'CLOBBERED' });
    assert.equal(bad.status, 409);

    const after = await getPad(server.baseUrl, padId);
    assert.equal(after.text, 'Hello World');
  });

  test('disjoint-span concurrent patches rebase cleanly and return merged text', async () => {
    const baseText = 'Alpha section line\n\nMiddle separator buffer\n\nOmega section line';
    const padId = await createPad(server.baseUrl);
    await putText(server.baseUrl, padId, { text: baseText, baseVersion: 0 });
    const initial = await getPad(server.baseUrl, padId);

    const clientA = await createClient(server.wsUrl, padId);
    const clientB = await createClient(server.wsUrl, padId);
    await waitForMessage(clientA, (m) => m.type === 'hello');
    await waitForMessage(clientB, (m) => m.type === 'hello');
    clientA.drain();
    clientB.drain();

    const textA = 'Alpha-REBASED section line\n\nMiddle separator buffer\n\nOmega section line';
    const textB = 'Alpha section line\n\nMiddle separator buffer\n\nOmega-REBASED section line';

    clientA.socket.send(
      JSON.stringify({
        type: 'patch',
        padId,
        data: makePatch(baseText, textA),
        baseVersion: initial.textVersion,
        seq: 1,
        operationId: 'ot-a-1',
      })
    );
    const ackA = await waitForMessage(clientA, (m) => m.type === 'patch-ack');
    assert.equal(ackA.textVersion, initial.textVersion + 1);

    // Client B still sends based on initial.textVersion (stale, but disjoint span)
    clientB.socket.send(
      JSON.stringify({
        type: 'patch',
        padId,
        data: makePatch(baseText, textB),
        baseVersion: initial.textVersion,
        seq: 1,
        operationId: 'ot-b-1',
      })
    );
    const ackB = await waitForMessage(clientB, (m) => m.type === 'patch-ack' || m.type === 'patch-nack');
    assert.equal(ackB.type, 'patch-ack');
    assert.equal(ackB.rebased, true);
    assert.equal(ackB.textVersion, initial.textVersion + 2);
    assert.ok(ackB.text.includes('Alpha-REBASED'));
    assert.ok(ackB.text.includes('Omega-REBASED'));

    const finalPad = await getPad(server.baseUrl, padId);
    assert.equal(finalPad.text, ackB.text);
    assert.equal(finalPad.textVersion, initial.textVersion + 2);
    await closeClient(clientA);
    await closeClient(clientB);
  });

  test('overlapping stale patches still NACK rather than corrupting text', async () => {
    const baseText = 'Header: original value\nFooter';
    const padId = await createPad(server.baseUrl);
    await putText(server.baseUrl, padId, { text: baseText, baseVersion: 0 });
    const initial = await getPad(server.baseUrl, padId);

    const clientA = await createClient(server.wsUrl, padId);
    const clientB = await createClient(server.wsUrl, padId);
    await waitForMessage(clientA, (m) => m.type === 'hello');
    await waitForMessage(clientB, (m) => m.type === 'hello');

    clientA.socket.send(
      JSON.stringify({
        type: 'patch',
        padId,
        data: makePatch(baseText, 'Header: serverWins value\nFooter'),
        baseVersion: initial.textVersion,
      })
    );
    await waitForMessage(clientA, (m) => m.type === 'patch-ack');

    clientB.drain();
    clientB.socket.send(
      JSON.stringify({
        type: 'patch',
        padId,
        data: makePatch(baseText, 'Header: clientConflict value\nFooter'),
        baseVersion: initial.textVersion,
      })
    );
    const nackB = await waitForMessage(clientB, (m) => m.type === 'patch-ack' || m.type === 'patch-nack');
    assert.equal(nackB.type, 'patch-nack');
    assert.equal(nackB.reason, 'version_conflict');

    const finalPad = await getPad(server.baseUrl, padId);
    assert.equal(finalPad.text, 'Header: serverWins value\nFooter');
    await closeClient(clientA);
    await closeClient(clientB);
  });

  test('presence relays 1-based cursor line and closes invalid line frames with 4400', async () => {
    const stateRes = await fetch(`${server.baseUrl}/api/state`);
    const stateBody = await stateRes.json();
    const existingPublic = (stateBody.pads || []).find((p) => !p.hasPassword && !p.ownerUserId);
    const padId = existingPublic ? existingPublic.id : await createPad(server.baseUrl);
    const clientA = await createClient(server.wsUrl, padId);
    const clientB = await createClient(server.wsUrl, padId);
    await waitForMessage(clientA, (m) => m.type === 'hello');
    await waitForMessage(clientB, (m) => m.type === 'hello');
    clientB.drain();

    clientA.socket.send(
      JSON.stringify({ type: 'presence', name: 'Alice', active: true, line: 12 })
    );
    const pres = await waitForMessage(
      clientB,
      (m) => m.type === 'presence' && m.line === 12
    );
    assert.equal(pres.name, 'Alice');
    assert.equal(pres.active, true);
    assert.equal(pres.line, 12);

    const badClient = await createClient(server.wsUrl, padId);
    await waitForMessage(badClient, (m) => m.type === 'hello');
    const closePromise = new Promise((resolve) => {
      badClient.socket.once('close', (code) => resolve(code));
    });
    badClient.socket.send(JSON.stringify({ type: 'presence', line: 0 }));
    const closeCode = await closePromise;
    assert.equal(closeCode, 4400);

    await closeClient(clientA);
    await closeClient(clientB);
  });
});
