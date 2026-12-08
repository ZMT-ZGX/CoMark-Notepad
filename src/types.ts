/**
 * Core type definitions for CoMark-Notepad.
 *
 * These types describe every entity persisted in the JSON store and every
 * message exchanged over WebSocket.  Zod schemas in `src/validators/`
 * should stay aligned with the shapes defined here.
 */

// eslint-disable-next-line @typescript-eslint/no-unused-vars
import type { Request } from 'express';
import type { WebSocket } from 'ws';

// ── Entities ────────────────────────────────────────────────────────

export interface Pad {
  id: number;
  text: string;
  textVersion: number;
  password: string | null;
  createdAt: number;
  ownerUserId: string | null;
  creatorCode: string | null;
  // Soft delete (trash): NULL = active. A soft-deleted pad keeps its row, id,
  // version, file references and revisions so a restore is zero-migration.
  deletedAt: number | null;
  // Revision-throttle bookkeeping (when/which version the last snapshot was
  // taken at). Lives on the pads row so the per-write throttle check reads the
  // same meta row the write already touched — no second lookup on the hot path.
  lastRevisionAt: number | null;
  lastRevisionVersion: number;
  // Explicit title chosen by the user (PATCH /api/pads/:id). NULL = unnamed,
  // in which case the effective title is derived from the body's first line
  // (utils/padTitle). It is CONTENT for visibility purposes: a locked pad's
  // title is not revealed without a valid unlock token.
  title: string | null;
  folder: string | null;
  tags: string[];
  pinned: boolean;
  // Start of the body. Present only on rows from the with-head queries, which
  // exist so a title can be derived without loading a whole body. `text` stays
  // empty on those rows.
  head?: string;
}

// Full-body snapshot of a pad at a given text_version (revision history).
export interface PadRevision {
  id: number;
  padId: number;
  text: string;
  textVersion: number;
  authorCode: string | null;
  createdAt: number;
}

// Revision metadata as returned by list endpoints — never carries `text`.
export interface PadRevisionMeta {
  id: number;
  padId: number;
  textVersion: number;
  authorCode: string | null;
  createdAt: number;
  charCount: number;
}

export interface FileInfo {
  id: string;
  filename: string;
  originalName: string;
  size: number;
  mimeType: string;
  createdAt: number;
  ownerUserId: string | null;
  padId: number;
}

export interface User {
  code: string;
  createdAt: number;
  displayName: string | null;
}

export interface WriteAccessStatus {
  allowed: boolean;
  // 'open' — the gate is off entirely (LAN / single-user installs).
  // 'passphrase' | 'admin' — an active grant backs this decision.
  source: 'open' | 'passphrase' | 'admin' | null;
  expiresAt: number | null;
  permanent: boolean;
  // Whole days remaining; null when there is no expiry or no access.
  daysRemaining: number | null;
}

// Write-access grant. Bound to a user code (not a cookie) so an admin can
// list, grant and revoke it server-side. expiresAt === null means permanent.
export interface WriteGrant {
  userCode: string;
  // 'passphrase' — redeemed a time-limited code; 'admin' — granted by an admin.
  source: 'passphrase' | 'admin';
  grantedAt: number;
  expiresAt: number | null;
  lastUsedAt: number | null;
  grantedBy: string | null;
}

export interface Invitation {
  token: string;
  creatorCode: string | null;
  maxUses: number;
  useCount: number;
  expiresAt: number | null;
  createdAt: number;
}

export interface AccessGrant {
  inviteToken: string;
  grantorCode: string | null;
  granteeCode: string | null;
  grantedAt: number;
}

// ── WebSocket messages ──────────────────────────────────────────────

export interface WsTextUpdate {
  type: 'text-update';
  padId: number;
  text: string;
  textVersion: number;
}

// Broadcast frame for remote edits. Carries the diff only — the receiver
// reconstructs the body by applying `data` to its shadow; a receiver whose
// shadow can't take the patch resyncs over HTTP (GET pad text). Sending the
// authoritative body alongside the diff doubled outbound bytes per keystroke
// for a fallback the failure path already covers.
export interface WsPatch {
  type: 'patch';
  padId: number;
  data: string;
  textVersion: number;
  senderId: string | null;
  operationId?: string;
  baseVersion?: number;
}

// Sender-only confirmation. Because the server applies a patch only when the
// client-supplied baseVersion matches its current textVersion, an ack implies
// the server body now equals the text the client sent — so the ack carries no
// body. `seq` lets the client match the ack to its single in-flight op.
export interface WsPatchAck {
  type: 'patch-ack';
  textVersion: number;
  seq?: number;
}

// Server → sender only. Issued when a patch fails to apply (concurrent
// conflict or malformed data). Carries the authoritative text so the client
// can reset its shadow and avoid permanent divergence.
export interface WsPatchNack {
  type: 'patch-nack';
  padId: number;
  text: string;
  textVersion: number;
}

export interface WsFileAdded {
  type: 'file-added';
  padId: number;
  file: FileInfo;
}

export interface WsFileDeleted {
  type: 'file-deleted';
  padId: number;
  fileId: string;
}

export interface WsPadCreated {
  type: 'pad-created';
  pad: PadMeta;
}

export interface WsPadDeleted {
  type: 'pad-deleted';
  padId: number;
}

// A pad came back from the trash. Distinct from pad-created so clients can
// refresh their list without mis-firing "new pad" UI affordances.
export interface WsPadRestored {
  type: 'pad-restored';
  pad: PadMeta;
}

export interface WsPadUpdated {
  type: 'pad-updated';
  pad: PadMeta;
}

export interface WsOnlineCount {
  type: 'online-count';
  count: number;
}

// Lightweight presence relay: the server never interprets presence state, it
// just rebroadcasts it to the pad (minus the sender) and announces removal on
// disconnect. `gone` frames have no user-supplied fields. Clients prune stale
// entries by timestamp, so a missed `gone` self-heals.
export interface WsPresence {
  type: 'presence';
  padId: number;
  wsId: string;
  name?: string;
  active?: boolean;
  line?: number;
  gone?: boolean;
}

// Server → all existing pad clients when a new client joins, so the newcomer
// can be greeted with an immediate presence snapshot from everyone else.
export interface WsPresenceRequest {
  type: 'presence-request';
  padId: number;
}

export interface WsHello {
  type: 'hello';
  wsId: string;
  padId: number;
  userId: string | null;
}

export type WsMessage =
  | WsTextUpdate
  | WsPatch
  | WsPatchAck
  | WsPatchNack
  | WsFileAdded
  | WsFileDeleted
  | WsPadCreated
  | WsPadDeleted
  | WsPadRestored
  | WsPadUpdated
  | WsOnlineCount
  | WsPresence
  | WsPresenceRequest
  | WsHello;

export type PadMeta = Pick<Pad, 'id' | 'createdAt'> & {
  hasPassword: boolean;
  ownerUserId: string | null;
  title?: string | null;
  folder?: string | null;
  tags?: string[];
  pinned?: boolean;
};

// ── Express extensions ──────────────────────────────────────────────

declare global {
  // eslint-disable-next-line @typescript-eslint/no-namespace
  namespace Express {
    interface Request {
      userId?: string | null;
    }
  }
}

// ── WebSocket extensions ────────────────────────────────────────────

export interface CoMarkWebSocket extends WebSocket {
  clientId: string;
  padId: number;
  userId: string | null;
  ipAddress: string;
  isAlive: boolean;
  // Verified session token from handshake; re-checked on logout and heartbeat.
  sessionToken: string | null;
  // Unlock token presented at connect time for password-protected pads.
  // Re-validated on every patch so expiry / password-change revokes writes.
  unlockToken: string | null;
  // Client IP key for cross-connection rate limiting in handlers.ts
  clientIp?: string;
  // Validated pad-room admission flag
  isAuthenticated?: boolean;
  // Per-connection general frame rate-limit state
  frameWindowStart?: number;
  frameCount?: number;
  patchWindowStart: number;
  patchCount: number;
  // Timestamp of the last relayed presence frame — throttles presence
  // rebroadcast per connection so a misbehaving client can't flood the room.
  lastPresenceSent: number;
}

export interface UnlockTokenEntry {
  padId: number;
  expires: number;
}

// ── Data Store interface ────────────────────────────────────────────

export interface DataStore {
  FILES_DIR: string;

  // Pad
  findPadById(id: number): Pad | undefined;
  // Metadata only — omits `text` but carries the real `textVersion`, for
  // listing, lock checks and permission/version decisions.
  findPadMetaById(id: number): Pad | undefined;
  findAllPadMeta(): Pad[];
  // Same rows plus `head` (the start of each body), for deriving titles.
  // The head is content: reveal it only under the locked-pad rule.
  findAllPadMetaWithHead(): Pad[];
  countPads(): number;
  createPad(pad: Partial<Pad> & { ownerUserId?: string | null; creatorCode?: string | null }): Pad;
  updatePadText(id: number, text: string): Pad | null;
  // Set the explicit title; null clears it. Keeps the search index in step.
  updatePadTitle(id: number, title: string | null): Pad | null;
  updatePadMeta(
    id: number,
    patch: { title?: string | null; folder?: string | null; tags?: string[]; pinned?: boolean }
  ): Pad | null;
  updatePadPassword(id: number, hash: string | null, expectedHash?: string | null): Pad | null;
  removePad(id: number): void;
  purgeTrashedPad(id: number): { purged: boolean; files: Array<{ id: string; filename: string }> };

  // Soft delete / trash (revision-history-and-trash.md §5.3)
  softDeletePad(id: number, deletedAt: number): boolean;
  restorePad(id: number): Pad | null;
  // Trash lookups — include soft-deleted rows the regular meta queries exclude.
  findTrashPadMetaById(id: number): (Pad & { charCount: number }) | undefined;
  listTrashMeta(): Array<Pad & { charCount: number }>;
  findExpiredTrash(ttlMs: number): Array<{ id: number }>;

  // Revision history. One transaction: snapshot + prune to the per-pad
  // ceiling (first-version anchor always kept) + throttle bookkeeping.
  writeSnapshot(
    rev: { padId: number; text: string; textVersion: number; authorCode: string | null },
    maxPerPad: number
  ): PadRevision;
  listRevisions(padId: number): PadRevisionMeta[];
  findRevision(padId: number, revisionId: number): PadRevision | undefined;

  // File
  findFileById(id: string): FileInfo | undefined;
  // Targeted lookups. Reading every file row materializes all rows unnecessarily.
  findFilesByPadId(padId: number): FileInfo[];
  findFilesByPadIds(padIds: number[]): FileInfo[];
  // Legacy rows with no pad attribution; kept for the null-padId visibility
  // branch in getState.
  findFilesWithoutPad(): FileInfo[];
  createFile(info: FileInfo): FileInfo;
  sumFileBytes(ownerUserId?: string | null): number;
  removeFile(id: string): void;
  removeFilesMany(ids: string[]): void;

  // User
  userExists(code: string): boolean;
  createUser(user: User): User;
  findUserByCode(code: string): User | undefined;
  findAllUsers(): User[];
  setUserDisplayName(code: string, displayName: string | null): boolean;

  // Write grant
  findWriteGrant(code: string): WriteGrant | undefined;
  findAllWriteGrants(): WriteGrant[];
  upsertWriteGrant(grant: WriteGrant): WriteGrant;
  removeWriteGrant(code: string): boolean;
  touchWriteGrant(code: string, expiresAt: number | null): void;

  // Invitation
  createInvitation(invite: Invitation): Invitation;
  findInvitationByToken(token: string): Invitation | undefined;
  removeInvitation(token: string): { ok: boolean; revokedGrants: number } | false;
  hasAccessGrant(grantor: string | null, grantee: string | null): boolean;
  listGrantorCodesByGrantee(grantee: string): Set<string>;
  addAccessGrant(grant: AccessGrant): void;
  listInvitationsByCreator(code: string | null): Invitation[];
  listGrantsByGrantee(code: string | null): AccessGrant[];

  // Search. Both queries take the ids of the pads the caller may read: the
  // relevance cap is applied in SQL, so it must come AFTER the permission
  // filter, not before it.
  searchPads(matchQuery: string, padIds: number[], shortTokens?: string[]): SearchRow[];
  searchPadsLike(tokens: string[], padIds: number[]): SearchRow[];
}

/** One full-text search hit: pad id, a leading excerpt of the body, and highlighted snippet. */
export interface SearchRow {
  id: number;
  content: string;
  snippet: string;
}

// ── Broadcast ───────────────────────────────────────────────────────

export interface Broadcast {
  toPad(
    padId: number,
    data: WsMessage,
    excludeWsId?: string | null,
    filter?: (ws: CoMarkWebSocket) => boolean
  ): void;
  toAll(data: WsMessage, filter?: (ws: CoMarkWebSocket) => boolean): void;
}

// ── Services ────────────────────────────────────────────────────────

// Compile-time type imports of service classes (no runtime circular dep)
import type PadService = require('./services/padService');
import type FileService = require('./services/fileService');
import type InviteService = require('./services/inviteService');
import type ConvertService = require('./services/convertService');
import type VersionService = require('./services/versionService');
import type WriteAccessService = require('./services/writeAccessService');

export interface Services {
  // Unified data-access facade — the only object route handlers and services
  // may touch for persistence (AGENTS.md: never reach into `db` directly).
  store: DataStore;
  db: typeof import('./db');
  padService: PadService;
  fileService: FileService;
  inviteService: InviteService;
  convertService: ConvertService;
  versionService: VersionService;
  writeAccessService: WriteAccessService;
}

// ── Unlock token entry ──────────────────────────────────────────────

export interface UnlockTokenEntry {
  padId: number;
  expires: number;
}
