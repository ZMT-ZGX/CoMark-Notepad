'use strict';

import type { CoMarkWebSocket } from '../types';

const connections = require('./connections');

/**
 * Serialize a frame ONCE per broadcast. `ws` UTF-8 encodes a string payload
 * again for every socket it is written to, so a full-body `text-update`
 * (up to 100KB) paid that encoding once per peer. A Buffer is framed as-is.
 *
 * `binary: false` is load-bearing: sent with the default flag a Buffer becomes
 * a BINARY frame, which browsers deliver as a Blob — the clients' JSON.parse
 * expects a string. With it the wire format is byte-for-byte what a string
 * send produces.
 */
function encodeFrame(data: any): Buffer {
  return Buffer.from(JSON.stringify(data), 'utf8');
}

function toPad(
  padId: number,
  data: any,
  excludeWsId?: string | null,
  filter?: (ws: CoMarkWebSocket) => boolean
): void {
  const set = connections.getPadClients(padId);
  if (!set || set.size === 0) return;
  const msg = encodeFrame(data);
  let dead: CoMarkWebSocket[] | null = null;
  for (const ws of set as Set<CoMarkWebSocket>) {
    if (excludeWsId && ws.clientId === excludeWsId) continue;
    if (filter && !filter(ws)) continue;
    if (ws.readyState !== 1) {
      (dead ??= []).push(ws);
      continue;
    }
    try {
      ws.send(msg, { binary: false });
    } catch {
      (dead ??= []).push(ws);
    }
  }
  if (dead) {
    for (const ws of dead) connections.remove(ws);
  }
}

function toAll(data: any, filter?: (ws: CoMarkWebSocket) => boolean): void {
  const msg = encodeFrame(data);
  const allClients: CoMarkWebSocket[] = [];
  // Collect all active clients first (snapshot), to avoid mutation during iteration
  connections.forEach((ws: CoMarkWebSocket) => {
    if (ws.readyState === 1) {
      if (!filter || filter(ws)) allClients.push(ws);
    } else {
      connections.remove(ws);
    }
  });
  for (const ws of allClients) {
    try {
      ws.send(msg, { binary: false });
    } catch {
      connections.remove(ws);
    }
  }
}

module.exports = { toPad, toAll };
