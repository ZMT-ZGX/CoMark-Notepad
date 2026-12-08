'use strict';

/**
 * WebSocket server initialization.
 *
 * Connection lifecycle (reserve → validate → auth → finalize → heartbeat)
 * lives here; message dispatch is delegated to `handlers.ts` and
 * validation to `validate.ts`.
 */

import type { CoMarkWebSocket } from '../types';
const { WebSocketServer } = require('ws');
const connections = require('./connections');
const broadcast = require('./broadcast');
const session = require('../auth/session');
const { parseCookies } = require('../middlewares/auth');
const { isAllowedOrigin } = require('../middlewares/security');
const db = require('../db');
const { generateId } = require('../utils/crypto');
const { resolveClientIp, clientIpKey } = require('../utils/clientIp');
const logger = require('../utils/logger');
const { safeClose } = require('./close');
const {
  MAX_WS_CONNECTIONS,
  MAX_WS_CONNECTIONS_PER_IP,
  HEARTBEAT_INTERVAL_MS,
  JSON_BODY_LIMIT,
  WS_ALLOW_NO_ORIGIN,
} = require('../config');
const { parseWsMessage } = require('./validate');
const { handleMessage } = require('./handlers');

// Minimum gap between room-wide presence-throttle resets for the same pad.
const PRESENCE_RESET_COOLDOWN_MS = 2000;
const lastPresenceResetAt = new Map<number, number>();

/**
 * Reject a frame: close with a fixed, short reason and keep the detail in the
 * log instead.
 *
 * Two constraints force this shape:
 *  1. `ws` throws a synchronous RangeError when a close reason exceeds 123
 *     bytes (handled centrally by `safeClose`), and the throw would happen
 *     inside the `message` listener — nothing catches it there, so the
 *     process dies.
 *  2. Echoing validation detail back to the client leaks the schema.
 */
function rejectFrame(ws: CoMarkWebSocket, reason: string, detail: string): void {
  logger.warn('WS frame rejected', {
    padId: ws.padId,
    clientId: ws.clientId,
    detail: detail.slice(0, 200),
  });
  safeClose(ws, 4400, reason);
}

// Database lookups needed during connection admission. Injected via `deps` so
// initWSS stays testable and the admission path follows the same DI shape as
// the message handlers (`patchDeps`); defaults to the real db modules.
interface WsAdmissionDeps {
  db?: typeof db;
}

function initWSS(
  server: any,
  padService: any,
  writeAccessService?: any,
  deps: WsAdmissionDeps = {}
): { wss: any; heartbeatTimer: ReturnType<typeof setInterval> } {
  const admissionDb = deps.db || db;
  const wss = new WebSocketServer({ server, maxPayload: JSON_BODY_LIMIT });
  const patchDeps = { padService, writeAccessService };

  wss.on('connection', (ws: CoMarkWebSocket, req: any) => {
    const clientIp = clientIpKey(resolveClientIp(req));
    let reserved = false;
    const releaseReservation = () => {
      if (!reserved) return;
      reserved = false;
      connections.releaseReservation(clientIp);
    };
    ws.on('error', () => {
      releaseReservation();
      connections.remove(ws);
    });

    try {
      // ── Connection ceilings ──────────────────────────────────────
      if (connections.getTotalCount() + connections.getPendingTotal() >= MAX_WS_CONNECTIONS) {
        safeClose(ws, 1013, 'Server overloaded');
        return;
      }
      if (
        connections.getIpCount(clientIp) + connections.getPendingIpCount(clientIp) >=
        MAX_WS_CONNECTIONS_PER_IP
      ) {
        safeClose(ws, 1013, 'Connection limit reached for this IP');
        return;
      }

      // ── Origin check ─────────────────────────────────────────────
      const origin = req.headers.origin;
      // `isAllowedOrigin` returns true for a MISSING origin, a fail-open default
      // that admits any client which simply omits the header. Browsers always
      // send Origin on a WS handshake, so the only clients that omit it are
      // non-browser ones: fail closed unless the operator opted in.
      if (!origin ? !WS_ALLOW_NO_ORIGIN : !isAllowedOrigin(origin)) {
        safeClose(ws, 4400, 'Invalid origin');
        return;
      }

      // ── Parse padId ──────────────────────────────────────────────
      const url = new URL(req.url || '/', 'http://localhost');
      const rawPadParam = url.searchParams.get('pad');
      const rawPad = Number(rawPadParam);
      if (!Number.isInteger(rawPad) || rawPad <= 0) {
        safeClose(ws, 4400, 'Invalid pad id');
        return;
      }
      const padId = rawPad;

      // ── Session ──────────────────────────────────────────────────
      const cookieToken = parseCookies(req.headers.cookie || '')['session_token'];
      const token = cookieToken || null;
      const userId = session.verify(token);
      ws.userId = userId && admissionDb.users.exists(userId) ? userId : null;

      // ── Access control ───────────────────────────────────────────
      const targetPad = admissionDb.pads.findById(padId);
      if (!targetPad) {
        safeClose(ws, 4404, 'Pad not found');
        return;
      }
      if (!targetPad.ownerUserId || targetPad.ownerUserId === ws.userId) {
        // Public pad or owner — allow
      } else if (
        !ws.userId ||
        !admissionDb.invitations.hasAccessGrant(targetPad.ownerUserId, ws.userId)
      ) {
        safeClose(ws, 4401, 'Access denied');
        return;
      }

      // ── Finalize: register connection, bind message/close handlers ──
      function finalizeConnection(unlockToken: string | null = null) {
        ws.ipAddress = clientIp;
        ws.clientIp = clientIp;
        ws.isAuthenticated = true;
        ws.clientId = generateId();
        ws.padId = padId;
        ws.isAlive = true;
        ws.sessionToken = ws.userId ? token : null;
        ws.unlockToken = unlockToken;
        ws.frameWindowStart = Date.now();
        ws.frameCount = 0;
        ws.patchWindowStart = Date.now();
        ws.patchCount = 0;
        ws.lastPresenceSent = 0;

        releaseReservation();
        connections.add(ws, {
          clientId: ws.clientId,
          padId,
          userId: ws.userId,
          ipAddress: clientIp,
        });

        ws.on('pong', () => {
          ws.isAlive = true;
        });
        ws.on('close', () => {
          connections.remove(ws);
          const remaining = connections.getPadCount(padId);
          // Drop cooldown state for pads nobody is on, so the map can't grow
          // without bound on a long-lived server.
          if (!remaining) lastPresenceResetAt.delete(padId);
          broadcast.toPad(padId, { type: 'online-count', padId, count: remaining });
          broadcast.toPad(padId, { type: 'presence', padId, wsId: ws.clientId, gone: true });
        });
        ws.on('message', (raw: Buffer) => {
          // Last-resort net: a throw from anywhere below would otherwise escape
          // into ws's receiver and take the process down. Reject-don't-crash.
          try {
            const now = Date.now();
            if (now - (ws.frameWindowStart || 0) > 60000) {
              ws.frameWindowStart = now;
              ws.frameCount = 0;
            }
            ws.frameCount = (ws.frameCount || 0) + 1;
            if (ws.frameCount > 360) {
              safeClose(ws, 4001, 'Rate limit exceeded');
              return;
            }
            // Non-patch control frames should never carry multi-MB payloads
            const byteLen = Buffer.isBuffer(raw) ? raw.byteLength : Buffer.byteLength(String(raw));
            if (byteLen > 4096) {
              // Only valid patch frames may exceed 4KB; peek before full parse
              let rawObj: unknown;
              try {
                rawObj = JSON.parse(raw as unknown as string);
              } catch {
                rejectFrame(ws, 'Invalid message', 'unparseable JSON');
                return;
              }
              if ((rawObj as any)?.type !== 'patch') {
                rejectFrame(ws, 'Invalid message', 'oversized control frame');
                return;
              }
              const parsed = parseWsMessage(rawObj);
              if (!parsed.ok) {
                rejectFrame(ws, 'Invalid message', parsed.error);
                return;
              }
              const integrity = admissionDb.databaseIntegrity?.();
              if (integrity && !integrity.ok) {
                logger.warn(
                  { padId: ws.padId, clientId: ws.clientId },
                  'Patch refused: database integrity check failed (instance is read-only)'
                );
                safeClose(ws, 1013, 'Database integrity check failed');
                return;
              }
              handleMessage(ws, parsed.data, patchDeps);
              return;
            }

            let rawObj: unknown;
            try {
              rawObj = JSON.parse(raw as unknown as string);
            } catch {
              rejectFrame(ws, 'Invalid message', 'unparseable JSON');
              return;
            }
            const parsed = parseWsMessage(rawObj);
            if (!parsed.ok) {
              rejectFrame(ws, 'Invalid message', parsed.error);
              return;
            }
            if (parsed.data.type === 'auth') {
              rejectFrame(ws, 'Invalid message', 'unexpected auth frame');
              return;
            }
            const integrity = admissionDb.databaseIntegrity?.();
            if (parsed.data.type === 'patch' && integrity && !integrity.ok) {
              logger.warn(
                { padId: ws.padId, clientId: ws.clientId },
                'Patch refused: database integrity check failed (instance is read-only)'
              );
              safeClose(ws, 1013, 'Database integrity check failed');
              return;
            }
            handleMessage(ws, parsed.data, patchDeps);
          } catch (err) {
            logger.error({ err }, 'WS message handler failed');
            safeClose(ws, 4000, 'Internal error');
          }
        });

        // ── Hello + presence bootstrap ────────────────────────────
        ws.send(JSON.stringify({ type: 'hello', wsId: ws.clientId, padId, userId: ws.userId }));
        // A joiner clears the room's presence throttle so everyone answers the
        // request below immediately instead of waiting out their 400ms window.
        // Without a cooldown a client that reconnects in a loop makes every peer
        // rebroadcast on every join — O(N^2) frames from a single socket — so the
        // reset is capped at one per pad per PRESENCE_RESET_COOLDOWN_MS.
        const now = Date.now();
        if (now - (lastPresenceResetAt.get(padId) || 0) >= PRESENCE_RESET_COOLDOWN_MS) {
          lastPresenceResetAt.set(padId, now);
          for (const peer of connections.getPadClients(padId) || []) {
            peer.lastPresenceSent = 0;
          }
        }
        broadcast.toPad(padId, { type: 'presence-request', padId });
        broadcast.toPad(padId, {
          type: 'online-count',
          padId,
          count: connections.getPadCount(padId),
        });
      }

      // ── Password-protected pad: auth handshake ──────────────────
      if (targetPad.password) {
        // Reserve a slot only for admitted sockets entering the async auth window.
        // Do NOT release the slot before close completes — ws.once('close', releaseReservation)
        // keeps the slot held until the handshake teardown finishes.
        connections.reserve(clientIp);
        reserved = true;
        ws.once('close', releaseReservation);
        const rejectAndTerminate = (code: number, reason: string) => {
          safeClose(ws, code, reason);
          setTimeout(() => {
            try {
              if (ws.readyState !== 3) ws.terminate();
            } catch {}
          }, 2000).unref?.();
        };
        const authTimer = setTimeout(() => {
          rejectAndTerminate(4403, 'Pad locked');
        }, 1500);
        ws.once('close', () => clearTimeout(authTimer));
        ws.once('message', (raw: Buffer) => {
          clearTimeout(authTimer);
          try {
            let rawObj: unknown;
            try {
              rawObj = JSON.parse(raw as unknown as string);
            } catch {
              rejectFrame(ws, 'Invalid message', 'auth handshake: unparseable JSON');
              return;
            }
            const parsed = parseWsMessage(rawObj);
            if (!parsed.ok) {
              rejectFrame(ws, 'Invalid message', parsed.error);
              return;
            }
            if (parsed.data.type !== 'auth') {
              rejectFrame(ws, 'Expected auth message', `got ${parsed.data.type}`);
              return;
            }
            if (!padService || !padService.isValidUnlockToken(parsed.data.padToken, padId)) {
              rejectAndTerminate(4403, 'Pad locked');
              return;
            }
            // Re-verify session, pad existence & invite grant after the async auth wait
            if (ws.userId && (!token || !session.verify(token))) {
              rejectAndTerminate(4401, 'Session expired');
              return;
            }
            const latestPad = admissionDb.pads.findById(padId);
            if (!latestPad) {
              rejectAndTerminate(4404, 'Pad not found');
              return;
            }
            if (
              latestPad.ownerUserId &&
              latestPad.ownerUserId !== ws.userId &&
              (!ws.userId ||
                !admissionDb.invitations.hasAccessGrant(latestPad.ownerUserId, ws.userId))
            ) {
              rejectAndTerminate(4401, 'Access denied');
              return;
            }
            finalizeConnection(parsed.data.padToken);
          } catch (err) {
            logger.error({ err }, 'WS auth handshake failed');
            rejectAndTerminate(4000, 'Internal error');
          }
        });
      } else {
        finalizeConnection(null);
      }
    } catch (err) {
      logger.warn({ err }, 'WS connection error');
      releaseReservation();
      safeClose(ws, 4400, 'Invalid request');
    }
  });

  // ── Heartbeat ────────────────────────────────────────────────────
  const heartbeatTimer = setInterval(() => {
    const snapshot: CoMarkWebSocket[] = [];
    connections.forEach((ws: CoMarkWebSocket) => snapshot.push(ws));
    for (const ws of snapshot) {
      try {
        if (ws.readyState !== 1) {
          connections.remove(ws);
          continue;
        }
        if (ws.sessionToken && !session.verify(ws.sessionToken)) {
          safeClose(ws, 4401, 'Session expired');
          continue;
        }
        const meta = admissionDb.pads.findByIdMeta(ws.padId);
        if (!meta) {
          safeClose(ws, 4404, 'Pad not found');
          continue;
        }
        if (
          meta.ownerUserId &&
          meta.ownerUserId !== ws.userId &&
          (!ws.userId || !admissionDb.invitations.hasAccessGrant(meta.ownerUserId, ws.userId))
        ) {
          safeClose(ws, 4401, 'Access denied');
          continue;
        }
        if (
          ws.unlockToken &&
          padService &&
          !padService.isValidUnlockToken(ws.unlockToken, ws.padId)
        ) {
          safeClose(ws, 4403, 'Pad locked');
          continue;
        }
        if (ws.isAlive === false) {
          ws.terminate();
          continue;
        }
        ws.isAlive = false;
        ws.ping();
      } catch {
        try {
          ws.terminate();
        } catch {}
        connections.remove(ws);
      }
    }
  }, HEARTBEAT_INTERVAL_MS);

  return { wss, heartbeatTimer };
}

module.exports = { initWSS };
