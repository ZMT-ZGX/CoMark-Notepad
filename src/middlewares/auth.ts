'use strict';

const crypto = require('crypto');
const session = require('../auth/session');
const users = require('../db/users');
const { ADMIN_TOKEN } = require('../config');

function parseCookies(cookieHeader: string | undefined): Record<string, string> {
  const result: Record<string, string> = Object.create(null);
  if (!cookieHeader) return result;
  for (const pair of cookieHeader.split(';')) {
    const idx = pair.indexOf('=');
    if (idx < 0) continue;
    const key = pair.slice(0, idx).trim();
    if (!key || key in result) continue; // RFC 6265 §5.4: first cookie wins
    const rawVal = pair.slice(idx + 1).trim();
    try {
      result[key] = decodeURIComponent(rawVal);
    } catch {
      result[key] = rawVal;
    }
  }
  return result;
}

// Authenticate middleware: sets req.userId, never blocks
function authenticate(req: any, res: any, next: any): void {
  const cookies = parseCookies(req.headers.cookie || '');
  const token = cookies.session_token || req.headers['x-session-token'] || null;
  const userId = session.verify(token);
  req.userId = userId && users.exists(userId) ? userId : null;
  next();
}

function isAdmin(req: any): boolean {
  if (!ADMIN_TOKEN) return false;
  let provided = req.headers['x-admin-token'] || '';
  if (Array.isArray(provided)) provided = provided[0] || '';
  if (typeof provided !== 'string' || !provided) return false;
  // Hash both values to fixed 32-byte digests to avoid leaking ADMIN_TOKEN length.
  const providedDigest = crypto.createHash('sha256').update(provided, 'utf8').digest();
  const expectedDigest = crypto.createHash('sha256').update(ADMIN_TOKEN, 'utf8').digest();
  return crypto.timingSafeEqual(providedDigest, expectedDigest);
}

module.exports = {
  parseCookies,
  authenticate,
  isAdmin,
};
