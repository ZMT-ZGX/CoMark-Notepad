'use strict';

const sqlite = require('./sqlite');

import type { User } from '../types';

const KNOWN_USERS_MAX = 10000;
const knownUsers = new Set<string>();
let cacheDb: any = null;

function rememberKnownUser(code: string): void {
  if (knownUsers.has(code)) return;
  if (knownUsers.size >= KNOWN_USERS_MAX) {
    const oldest = knownUsers.keys().next().value;
    if (oldest) knownUsers.delete(oldest);
  }
  knownUsers.add(code);
}

function syncUserCacheHandle(): void {
  const current = sqlite.getDb();
  if (cacheDb !== current) {
    knownUsers.clear();
    cacheDb = current;
  }
}

function rowToUser(row: any): User {
  return { code: row.code, createdAt: row.created_at, displayName: row.display_name ?? null };
}

function exists(code: string): boolean {
  syncUserCacheHandle();
  if (knownUsers.has(code)) return true;
  // Runs in the auth middleware on every request — keep it compiled once.
  const row = sqlite.prepareCached('SELECT 1 FROM users WHERE code = ?').get(code);
  if (row) {
    rememberKnownUser(code);
    return true;
  }
  return false;
}

function create(user: User): User {
  syncUserCacheHandle();
  sqlite
    .prepareCached('INSERT INTO users (code, created_at, display_name) VALUES (?, ?, ?)')
    .run(user.code, user.createdAt || Date.now(), user.displayName ?? null);
  rememberKnownUser(user.code);
  return user;
}

function findByCode(code: string): User | undefined {
  const row = sqlite.prepareCached('SELECT * FROM users WHERE code = ?').get(code);
  return row ? rowToUser(row) : undefined;
}

function findAll(): User[] {
  const db = sqlite.getDb();
  return db.prepare('SELECT * FROM users ORDER BY created_at').all().map(rowToUser);
}

function setDisplayName(code: string, displayName: string | null): boolean {
  const db = sqlite.getDb();
  const name = displayName && displayName.trim() ? displayName.trim().slice(0, 64) : null;
  return db.prepare('UPDATE users SET display_name = ? WHERE code = ?').run(name, code).changes > 0;
}

module.exports = {
  exists,
  create,
  findByCode,
  findAll,
  setDisplayName,
};
