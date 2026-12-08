'use strict';

/**
 * WebSocket message handlers.
 *
 * Extracted from the monolithic initWSS so each message type has its
 * own scope and the connection handler stays focused on lifecycle.
 *
 * Every handler receives the validated message (already parsed and
 * schema-checked by validate.ts) plus the socket context it needs.
 */

import type { CoMarkWebSocket } from '../types';
import type { WsClientMessage, WsPresenceMessage, WsPatchMessage } from './validate';

const broadcast = require('./broadcast');
const { safeClose } = require('./close');
const logger = require('../utils/logger');
const session = require('../auth/session');

const { WS_PATCH_WINDOW_MS, MAX_WS_PATCHES_PER_WINDOW } = require('../config');

// Cross-connection patch rate limit keyed by user or client IP so closing
// and reconnecting every few seconds cannot bypass MAX_WS_PATCHES_PER_WINDOW.
const actorPatchBuckets = new Map<string, { windowStart: number; count: number }>();
const MAX_ACTOR_BUCKETS = 10000;

function checkActorPatchLimit(ws: CoMarkWebSocket, now: number): boolean {
  const key = ws.userId ? `u:${ws.userId}` : `ip:${ws.clientIp || ws.ipAddress || 'unknown'}`;
  let bucket = actorPatchBuckets.get(key);
  if (!bucket || now - bucket.windowStart > WS_PATCH_WINDOW_MS) {
    bucket = { windowStart: now, count: 1 };
    actorPatchBuckets.delete(key);
    while (actorPatchBuckets.size >= MAX_ACTOR_BUCKETS) {
      const oldest = actorPatchBuckets.keys().next().value;
      if (!oldest) break;
      actorPatchBuckets.delete(oldest);
    }
    actorPatchBuckets.set(key, bucket);
    return true;
  }
  bucket.count += 1;
  return bucket.count <= MAX_WS_PATCHES_PER_WINDOW;
}

// ── Presence ───────────────────────────────────────────────────────

const PRESENCE_THROTTLE_MS = 400;

function handlePresence(ws: CoMarkWebSocket, msg: WsPresenceMessage): void {
  const now = Date.now();
  if (now - ws.lastPresenceSent < PRESENCE_THROTTLE_MS) return;
  ws.lastPresenceSent = now;
  broadcast.toPad(
    ws.padId,
    {
      type: 'presence',
      padId: ws.padId,
      wsId: ws.clientId,
      name: msg.name,
      active: msg.active,
      ...(msg.line !== undefined ? { line: msg.line } : {}),
    },
    ws.clientId
  );
}

// ── Patch ──────────────────────────────────────────────────────────

interface PatchDeps {
  padService: any;
  writeAccessService: any;
}

function handlePatch(ws: CoMarkWebSocket, msg: WsPatchMessage, deps: PatchDeps): void {
  const { padService, writeAccessService } = deps;

  // The schema guarantees a positive int, but the socket is the authority on
  // which pad this connection was admitted to. A mismatched (or stale) padId
  // means the client is confused about its own room — drop the frame rather
  // than write to whatever pad the socket happens to hold.
  if (msg.padId !== ws.padId) return;
  if (!padService || typeof padService.applyPatch !== 'function') return;
  if (ws.sessionToken && !session.verify(ws.sessionToken)) {
    safeClose(ws, 4401, 'Session expired');
    return;
  }

  // Write gate — re-checked on EVERY patch, never snapshotted from
  // connect time. A grant can expire or be revoked while this socket
  // is open, and this is the primary editing path.
  if (writeAccessService && writeAccessService.gated) {
    const writeStatus = writeAccessService.status(ws.userId || null, false);
    if (!writeStatus.allowed) {
      try {
        ws.send(JSON.stringify({ type: 'write-denied', padId: ws.padId, reason: 'no_grant' }));
      } catch {}
      safeClose(ws, 4405, 'Write access required');
      return;
    }
    // Sliding renewal — reuses writeStatus (one write_grants SELECT per patch,
    // not two).
    writeAccessService.renewFromStatus(ws.userId || null, writeStatus);
  }

  // Per-connection + per-actor patch rate limit (DoS hardening)
  const now = Date.now();
  if (now - ws.patchWindowStart > WS_PATCH_WINDOW_MS) {
    ws.patchWindowStart = now;
    ws.patchCount = 0;
  }
  ws.patchCount += 1;
  if (ws.patchCount > MAX_WS_PATCHES_PER_WINDOW || !checkActorPatchLimit(ws, now)) {
    logger.warn('WS patch rate limit exceeded, closing connection', {
      padId: ws.padId,
      clientId: ws.clientId,
      count: ws.patchCount,
    });
    safeClose(ws, 4001, 'Patch rate limit exceeded');
    return;
  }

  let result: any;
  try {
    result = padService.applyPatch(
      ws.userId,
      ws.padId,
      msg.data,
      ws.clientId,
      msg.operationId ?? null,
      msg.baseVersion ?? null,
      ws.unlockToken || null
    );
  } catch (err: any) {
    // AGENTS.md: patch failures must be visible. Rejecting here is
    // unobservable otherwise — the client would just sit on a stale shadow.
    logger.warn({ err, padId: ws.padId, clientId: ws.clientId }, 'applyPatch failed');
    return;
  }
  if (!result) return;
  try {
    if (result.denied) {
      safeClose(ws, 4401, 'Access denied');
      return;
    }
    if (result.notFound) {
      safeClose(ws, 4404, 'Pad not found');
      return;
    }
    if (result.locked) {
      safeClose(ws, 4403, 'Pad locked');
      return;
    }
    if (result.ok) {
      ws.send(
        JSON.stringify({
          type: 'patch-ack',
          textVersion: result.pad.textVersion,
          seq: msg.seq,
          ...(result.rebased ? { rebased: true, text: result.pad.text } : {}),
        })
      );
    } else {
      const reason = result.missingBaseVersion
        ? 'missing_base_version'
        : result.tooLarge
          ? 'text_too_long'
          : 'version_conflict';
      ws.send(
        JSON.stringify({
          type: 'patch-nack',
          padId: ws.padId,
          reason,
          text: result.pad.text,
          textVersion: result.pad.textVersion,
        })
      );
    }
  } catch (err) {
    logger.warn({ err, padId: ws.padId }, 'Failed to send patch ack/nack');
  }
}

// ── Dispatch ───────────────────────────────────────────────────────

/**
 * Route a validated client→server message to the right handler.
 * Unknown types are already rejected by parseWsMessage, so the
 * default branch should never be hit in practice.
 */
function handleMessage(ws: CoMarkWebSocket, msg: WsClientMessage, deps: PatchDeps): void {
  if (msg.type === 'presence') {
    handlePresence(ws, msg);
  } else if (msg.type === 'patch') {
    handlePatch(ws, msg, deps);
  }
  // Future message types: add an `else if` here and a handler above.
}

module.exports = { handleMessage };
