'use strict';

/**
 * Client address resolution for connections that never pass through Express.
 *
 * The WebSocket handshake is an HTTP `upgrade` event on the raw server, so
 * `app.set('trust proxy', TRUST_PROXY_HOPS)` never runs for it. Reading the
 * socket's remote address there meant that behind the documented Caddy/Nginx
 * topology EVERY socket carried the proxy's own address — and the per-IP
 * WebSocket ceiling collapsed into one bucket for the whole instance (the
 * 11th concurrent socket anywhere was refused with 1013).
 *
 * This module gives the WS path the same two properties the HTTP limiters
 * already had: proxy-hop awareness (TRUST_PROXY_HOPS) and IPv6 subnet
 * normalization (express-rate-limit's default keyGenerator).
 */

import type { IncomingMessage } from 'http';
const { TRUST_PROXY_HOPS } = require('../config');
const { ipKeyGenerator } = require('express-rate-limit');

function forwardedFor(req: IncomingMessage): string | null {
  const raw = req.headers['x-forwarded-for'];
  // Node folds repeated headers into one comma-separated string; an array can
  // still show up on a raw request object, so take the last element.
  const header = Array.isArray(raw) ? raw[raw.length - 1] : raw;
  return typeof header === 'string' && header ? header : null;
}

/**
 * The address a connection came from, honouring TRUST_PROXY_HOPS.
 *
 * Semantics match Express "trust N hops": hop 0 is the socket itself, and the
 * client is the Nth entry of X-Forwarded-For counted from the RIGHT — the one
 * appended by the last trusted proxy (N = 1 → the rightmost entry). With
 * N = 0 the header is ignored entirely, so a direct client cannot invent an
 * address for itself.
 *
 * A header that lists FEWER addresses than the trusted hop count does not
 * describe the configured chain, which leaves its remaining entries writable
 * by the client. Such a header is not trusted: the socket address is used, so
 * those clients share the proxy's bucket. That is deliberately more
 * conservative than Express (which would fall back to the leftmost,
 * client-controlled entry) — for a security limit, collapsing a bucket is the
 * failing-safe direction and splitting it is not.
 */
function resolveClientIp(req: IncomingMessage): string {
  const socketAddress = req.socket.remoteAddress || '';
  if (TRUST_PROXY_HOPS <= 0) return socketAddress;
  const header = forwardedFor(req);
  if (!header) return socketAddress;
  const hops = header
    .split(',')
    .map((entry) => entry.trim())
    .filter(Boolean);
  const index = hops.length - TRUST_PROXY_HOPS;
  if (index < 0) return socketAddress;
  return hops[index] || socketAddress;
}

/**
 * Rate-limit bucket key for a client address: IPv4 unchanged, IPv6 collapsed
 * to its /56 network (IPv4-mapped IPv6 unwrapped to the plain IPv4 form).
 *
 * This is the same normalization express-rate-limit applies by default on the
 * HTTP side. Without it a client rotating addresses inside its own /64 gets a
 * fresh bucket per connection on the WebSocket path only.
 */
function clientIpKey(ip: string): string {
  return ipKeyGenerator(String(ip || '').trim());
}

module.exports = { resolveClientIp, clientIpKey };
