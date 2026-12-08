'use strict';

const { verifySessionTokenWithExpiry } = require('../utils/crypto');
const revokedTokens = require('../db/revokedTokens');
const sqlite = require('../db/sqlite');
const logger = require('../utils/logger');

function isDbHealthy(): boolean {
  const integrity = sqlite.getIntegrity?.();
  return !integrity || !!integrity.ok;
}

const VERIFIED_CACHE_MAX = 2000;
const verifiedCache = new Map<string, { userId: string; expiresAt: number }>();

function revokeToken(token: string, expiresAtEpoch: number): void {
  verifiedCache.delete(token);
  revokedTokens.set(token, expiresAtEpoch);
  // With SQLite, revokedTokens.set() persists immediately to the revoked_tokens table
}

function isTokenRevoked(token: string): boolean {
  if (!revokedTokens.has(token)) return false;
  if (Date.now() / 1000 > revokedTokens.get(token)) {
    if (isDbHealthy()) revokedTokens.del(token); // expired, clean up
    return false;
  }
  return true;
}

// Cleanup revoked tokens every 10 minutes
const revokedCleanupTimer = setInterval(() => {
  if (isDbHealthy()) revokedTokens.cleanupExpired();
}, 600000);
revokedCleanupTimer.unref?.();

function verify(token: string | undefined | null): string | null {
  if (!token || isTokenRevoked(token)) {
    if (token) verifiedCache.delete(token);
    return null;
  }
  const nowSec = Date.now() / 1000;
  const cached = verifiedCache.get(token);
  if (cached) {
    if (nowSec <= cached.expiresAt) return cached.userId;
    verifiedCache.delete(token);
  }
  const verified = verifySessionTokenWithExpiry(token);
  if (!verified) return null;
  if (verifiedCache.size >= VERIFIED_CACHE_MAX) {
    const oldest = verifiedCache.keys().next().value;
    if (oldest) verifiedCache.delete(oldest);
  }
  verifiedCache.set(token, verified);
  return verified.userId;
}

// Restore revoked tokens from SQLite on startup
function restoreFromStore(): void {
  revokedTokens.restoreFromSQLite();
  logger.info(`Restored ${revokedTokens.size()} revoked tokens from SQLite`);
}

function getCleanupTimer(): ReturnType<typeof setInterval> {
  return revokedCleanupTimer;
}

module.exports = {
  verify,
  revokeToken,
  isTokenRevoked,
  restoreFromStore,
  getCleanupTimer,
};
