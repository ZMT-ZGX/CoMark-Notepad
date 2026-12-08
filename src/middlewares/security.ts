'use strict';

const net = require('net');
const rateLimit = require('express-rate-limit');
// Only truthy when the operator explicitly set this env var (not the localhost default).
// Normalize via WHATWG URL so trailing slashes / default ports / casing match
// browser Origin headers; unparseable values fail closed with a sentinel.
const EXPLICIT_PUBLIC_ORIGIN = (() => {
  const raw = process.env.PUBLIC_ORIGIN;
  if (!raw) return null;
  try {
    return new URL(raw).origin;
  } catch {
    return '__INVALID_PUBLIC_ORIGIN__';
  }
})();

function isPrivateIp(hostname: string): boolean {
  // Strip IPv6 address brackets (e.g. [::1], [fd00::1]) — URL().hostname
  // returns the literal bracketed form for IPv6 hosts.
  hostname = hostname.replace(/^\[/, '').replace(/\]$/, '');
  // Strip dotted IPv6-mapped IPv4 prefix (e.g. ::ffff:192.168.1.1)
  hostname = hostname.replace(/^::ffff:/i, '');
  // Decode WHATWG-normalized hex IPv6-mapped IPv4 (e.g. c0a8:101 -> 192.168.1.1)
  const hexMapped = hostname.match(/^([0-9a-f]{1,4}):([0-9a-f]{1,4})$/i);
  if (hexMapped) {
    const hi = parseInt(hexMapped[1], 16);
    const lo = parseInt(hexMapped[2], 16);
    hostname = `${(hi >> 8) & 0xff}.${hi & 0xff}.${(lo >> 8) & 0xff}.${lo & 0xff}`;
  }
  if (hostname === 'localhost' || hostname === '::1') return true;
  const m = hostname.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (m) {
    const a = +m[1],
      b = +m[2];
    return a === 127 || a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168);
  }
  // IPv6 unique local (fc00::/7 = fc00::/8 + fd00::/8) and link-local (fe80::/10)
  // NOTE: fc00::/7 occupies the first 7 bits 1111 110, so the second nibble is
  // either c or d. The original regex only matched fc00::/8, silently rejecting
  // the actually-assigned fd00::/8 range used by most LANs (CSRF 403 + WS 4400).
  // Brackets around the literal address (e.g. [fd00::1]) are already stripped above.
  if (
    net.isIPv6(hostname) &&
    (/^f[cd][0-9a-f]{2}:/i.test(hostname) || /^fe[89ab][0-9a-f]:/i.test(hostname))
  ) {
    return true;
  }
  return false;
}

function isAllowedOrigin(origin: string | undefined | null): boolean {
  if (!origin || origin === 'null') return false;
  if (EXPLICIT_PUBLIC_ORIGIN) {
    // Explicit PUBLIC_ORIGIN: only that origin is allowed (no private-IP bypass)
    return origin === EXPLICIT_PUBLIC_ORIGIN;
  }
  try {
    const parsed = new URL(origin);
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') return false;
    if (isPrivateIp(parsed.hostname)) return true;
  } catch {}
  return false;
}

function extractOriginFromReferer(referer: string | undefined): string | null {
  if (!referer) return null;
  try {
    return new URL(referer).origin;
  } catch {
    return null;
  }
}

function checkOrigin(req: any, res: any, next: any): void {
  if (req.method === 'GET' || req.method === 'HEAD' || req.method === 'OPTIONS') {
    return next();
  }
  const origin = req.headers.origin;
  if (origin) {
    if (isAllowedOrigin(origin)) return next();
  } else {
    // Exact match for /api/auth/register (browser register form sends no Origin/Referer initially)
    if (req.path === '/register' && req.baseUrl === '/api/auth') return next();
    const refererOrigin = extractOriginFromReferer(req.headers.referer);
    if (refererOrigin && isAllowedOrigin(refererOrigin)) return next();
  }
  return res.status(403).json({ error: 'Invalid origin' });
}

/**
 * Read unlock token(s) from the X-Pad-Token header only.
 * Query-string tokens are intentionally unsupported — they land in access /
 * proxy logs. Multiple tokens may be comma-separated (search / state).
 */
function extractPadTokens(req: any): string[] {
  const raw = req.headers && req.headers['x-pad-token'];
  if (!raw) return [];
  const value = Array.isArray(raw) ? raw[0] : raw;
  if (typeof value !== 'string' || !value) return [];
  return value
    .split(',')
    .map((s: string) => s.trim())
    .filter(Boolean);
}

function hasValidUnlockToken(padService: any, tokens: string[], padId: number): boolean {
  return tokens.some((t) => padService.isValidUnlockToken(t, padId));
}

/**
 * Factory: returns middleware that checks pad lock (password-protected pads).
 * @param {object} padService - PadService instance
 * @param {function} [padIdResolver] - (req) => number. Defaults to Number(req.params.id)
 */
function requirePadUnlock(
  padService: any,
  padIdResolver?: (req: any) => number
): (req: any, res: any, next: any) => void {
  return (req, res, next) => {
    const padId = padIdResolver ? padIdResolver(req) : Number(req.params.id);
    if (!Number.isInteger(padId) || padId <= 0) return next(); // let route handle validation
    // Meta lookup: the lock check only needs `password`, not the (up to
    // 100KB) pad body that findById would drag out on every locked-pad write.
    const pad = padService.getPadMetaById(padId);
    if (!pad || !pad.password) return next(); // no lock — proceed
    // Do not disclose lock status to users who cannot access this private pad;
    // let the route handler enforce Access denied / Not found.
    if (!padService.canAccessPad(req.userId || null, pad)) return next();
    const tokens = extractPadTokens(req);
    if (!hasValidUnlockToken(padService, tokens, pad.id)) {
      return res.status(403).json({ error: 'Pad locked', hasPassword: true });
    }
    next();
  };
}

function createRateLimiter(
  windowMs: number,
  max: number,
  error: string,
  extra: Record<string, any> = {}
) {
  return rateLimit({
    windowMs,
    max,
    standardHeaders: true,
    legacyHeaders: false,
    message: { error },
    ...extra,
  });
}

module.exports = {
  checkOrigin,
  requirePadUnlock,
  extractPadTokens,
  hasValidUnlockToken,
  isAllowedOrigin,
  isPrivateIp,
  createRateLimiter,
};
