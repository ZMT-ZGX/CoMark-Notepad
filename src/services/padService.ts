'use strict';

import type {
  DataStore,
  Broadcast,
  UnlockTokenEntry,
  CoMarkWebSocket,
  Pad,
  PadRevisionMeta,
  FileInfo,
  SearchRow,
} from '../types';
const logger = require('../utils/logger');
const {
  NotFoundError,
  ForbiddenError,
  BadRequestError,
  UnauthorizedError,
  AppError,
} = require('../utils/errors');
const { canAccessPad, canAccessFile, canManagePad } = require('../utils/auth');
const { hashPassword, verifyPassword, generateId } = require('../utils/crypto');
const { safeUnlink, resolveSafeFilePath } = require('../utils/file');
const { safeClose } = require('../ws/close');
const {
  MAX_PADS,
  UNLOCK_TOKEN_TTL_MS,
  TRASH_TTL_DAYS,
  FTS_SYNC_DEBOUNCE_MS,
} = require('../config');
const {
  derivePadTitle,
  normalizePadTitle,
  normalizeFolder,
  normalizeTags,
  titleLength,
  TITLE_MAX,
} = require('../utils/padTitle');
const { rebaseDisjoint } = require('../utils/otRebase');
import type VersionService = require('./versionService');

const MAX_RECENT_VERSIONS = 16;

class PadService {
  store: DataStore;
  broadcast: Broadcast;
  getPadClients: ((padId: number) => Set<CoMarkWebSocket> | undefined) | null;
  versionService: VersionService;
  unlockTokens: Map<string, UnlockTokenEntry>;
  unlockCleanupTimer: ReturnType<typeof setInterval>;
  // Reuse a single diff-match-patch instance across applyPatch calls to
  // avoid rebuilding its internal tables on every incoming patch.
  dmp: any;
  patchReceipts: Map<string, { padId: number; resultVersion: number; expires: number }>;
  private recentVersions: Map<number, Map<number, string>>;
  // Derived titles that a `pad-updated` frame has already announced, per pad,
  // and the pending debounced announces. A tab label only changes when the
  // body's first line does, so the frames are rare compared to edits.
  announcedTitles: Map<number, string | null>;
  lastTitleHeads: Map<number, string>;
  titleTimers: Map<number, ReturnType<typeof setTimeout>>;
  private hasGrantFn: (grantor: string | null, grantee: string | null) => boolean;
  private findPadFn: (id: number) => Pad | undefined;

  constructor(
    store: DataStore,
    broadcast: Broadcast,
    getPadClients: ((padId: number) => Set<CoMarkWebSocket> | undefined) | null = null,
    versionService: VersionService
  ) {
    this.store = store;
    this.broadcast = broadcast;
    this.getPadClients = getPadClients;
    this.versionService = versionService;
    this.dmp = null;
    this.patchReceipts = new Map();
    this.recentVersions = new Map();
    this.unlockTokens = new Map();
    this.announcedTitles = new Map();
    this.lastTitleHeads = new Map();
    this.titleTimers = new Map();
    this.hasGrantFn = this.store.hasAccessGrant.bind(this.store);
    this.findPadFn = this.store.findPadById.bind(this.store);
    this.unlockCleanupTimer = setInterval(() => {
      const now = Date.now();
      for (const [token, entry] of this.unlockTokens) {
        if (now > entry.expires) this.unlockTokens.delete(token);
      }
      for (const [operationId, entry] of this.patchReceipts) {
        if (now > entry.expires) this.patchReceipts.delete(operationId);
      }
    }, 600000);
    this.unlockCleanupTimer.unref?.();
  }

  /** Broadcast metadata safe for every connected client. */
  padMeta(pad: Pad) {
    return {
      id: pad.id,
      hasPassword: !!pad.password,
      createdAt: pad.createdAt,
      ownerUserId: pad.ownerUserId || null,
      ...(!pad.password
        ? {
            folder: pad.folder ?? null,
            tags: pad.tags ?? [],
            pinned: Boolean(pad.pinned),
          }
        : {}),
    };
  }

  /**
   * Effective title of a pad row: the explicit one, else one derived from the
   * start of the body. Meta rows carry that start in `head` (and an empty
   * `text`); full rows carry the body itself.
   */
  private titleOf(pad: Pad): string | null {
    return pad.title || derivePadTitle(pad.head ?? pad.text) || null;
  }

  private recordVersionSnapshot(padId: number, version: number, text: string): void {
    let history = this.recentVersions.get(padId);
    if (!history) {
      history = new Map();
      this.recentVersions.set(padId, history);
    }
    history.delete(version);
    history.set(version, text);
    while (history.size > MAX_RECENT_VERSIONS) {
      const oldest = history.keys().next().value;
      if (oldest === undefined) break;
      history.delete(oldest);
    }
  }

  private clearRecentVersions(padId: number): void {
    this.recentVersions.delete(padId);
  }

  private getDmp(): any {
    if (!this.dmp) {
      const DiffMatchPatch = require('diff-match-patch');
      this.dmp = new DiffMatchPatch();
    }
    return this.dmp;
  }

  private broadcastPadEvent(pad: { ownerUserId: string | null }, data: any): void {
    const hasGrantFn = this.hasGrantFn;
    this.broadcast.toAll(data, (ws) => {
      if (!pad.ownerUserId) return true;
      if (!ws.userId) return false;
      return ws.userId === pad.ownerUserId || hasGrantFn(pad.ownerUserId, ws.userId);
    });
  }

  private announceTitleIfChanged(pad: Pad): void {
    if (pad.title || pad.password) return;
    const head = pad.text.length > 400 ? pad.text.slice(0, 400) : pad.text;
    if (this.lastTitleHeads.get(pad.id) === head) return;
    this.lastTitleHeads.set(pad.id, head);
    const label = derivePadTitle(head);
    if (this.announcedTitles.get(pad.id) === label) return;
    this.announcedTitles.set(pad.id, label);
    if (this.titleTimers.has(pad.id)) return;
    const padId = pad.id;
    const timer = setTimeout(() => {
      this.titleTimers.delete(padId);
      try {
        const latest = this.store.findPadMetaById(padId);
        if (latest && !latest.title && !latest.password) {
          this.broadcastPadEvent(latest, { type: 'pad-updated', pad: this.padMeta(latest) });
        }
      } catch (err) {
        logger.warn({ err, padId }, 'Failed to notify clients of a title change');
      }
    }, FTS_SYNC_DEBOUNCE_MS);
    timer.unref?.();
    this.titleTimers.set(padId, timer);
  }

  /**
   * Rename a pad. A write path, so gated mode requires a grant. Manage-level
   * authorization, like setting a password and deleting: an invited member
   * can edit the body but not name the pad. A blank title clears the explicit
   * one, handing the pad back to its derived title.
   */
  async renamePad(
    userId: string | null,
    isAdminUser: boolean,
    padId: number,
    rawTitle: string | null
  ) {
    return this.updatePadMeta(userId, isAdminUser, padId, { title: rawTitle });
  }

  /**
   * 更新便签元信息（标题、文件夹、标签、置顶状态）。
   * 需要管理级权限；未提供任何字段时返回 400。
   */
  async updatePadMeta(
    userId: string | null,
    isAdminUser: boolean,
    padId: number,
    rawPatch: { title?: string | null; folder?: string | null; tags?: string[]; pinned?: boolean }
  ) {
    const pad = this.store.findPadMetaById(padId);
    if (!pad) throw NotFoundError('Pad not found');
    if (!this.canManagePad(userId, isAdminUser, pad)) {
      if (!userId) throw UnauthorizedError('Authentication required');
      throw ForbiddenError('Access denied');
    }
    const patch: {
      title?: string | null;
      folder?: string | null;
      tags?: string[];
      pinned?: boolean;
    } = {};
    let hasField = false;
    if (rawPatch.title !== undefined) {
      const title = rawPatch.title == null ? null : normalizePadTitle(rawPatch.title);
      if (title && titleLength(title) > TITLE_MAX) {
        throw BadRequestError(`Title is too long (max ${TITLE_MAX} characters)`);
      }
      patch.title = title;
      hasField = true;
    }
    if (rawPatch.folder !== undefined) {
      patch.folder = normalizeFolder(rawPatch.folder);
      hasField = true;
    }
    if (rawPatch.tags !== undefined) {
      patch.tags = normalizeTags(rawPatch.tags);
      hasField = true;
    }
    if (rawPatch.pinned !== undefined) {
      patch.pinned = Boolean(rawPatch.pinned);
      hasField = true;
    }
    if (!hasField) {
      throw BadRequestError('At least one metadata field is required');
    }
    const updated = this.store.updatePadMeta(padId, patch);
    if (!updated) throw NotFoundError('Pad not found');
    if (patch.title !== undefined) {
      this.announcedTitles.delete(padId);
      this.lastTitleHeads.delete(padId);
    }
    this.broadcastPadEvent(updated, { type: 'pad-updated', pad: this.padMeta(updated) });
    return {
      ok: true,
      title: updated.title,
      folder: updated.folder,
      tags: updated.tags,
      pinned: updated.pinned,
    };
  }

  createUnlockToken(padId: number): string {
    const token = generateId() + generateId();
    while (this.unlockTokens.size >= 10000) {
      const oldest = this.unlockTokens.keys().next().value;
      if (!oldest) break;
      this.unlockTokens.delete(oldest);
    }
    this.unlockTokens.set(token, { padId, expires: Date.now() + UNLOCK_TOKEN_TTL_MS });
    return token;
  }

  isValidUnlockToken(token: string | undefined | null, padId: number): boolean {
    if (!token) return false;
    const entry = this.unlockTokens.get(token);
    if (!entry) return false;
    if (Date.now() > entry.expires) {
      this.unlockTokens.delete(token);
      return false;
    }
    return entry.padId === padId;
  }

  canAccessPad(userId: string | null, pad: Pad): boolean {
    return canAccessPad(userId, pad, this.hasGrantFn);
  }

  canAccessFile(userId: string | null, file: FileInfo): boolean {
    return canAccessFile(userId, file, this.findPadFn, this.hasGrantFn);
  }

  canManagePad(userId: string | null, isAdminUser: boolean, pad: Pad): boolean {
    return canManagePad(userId, isAdminUser, pad);
  }

  /** Metadata-only lookup (no body read) — lock/permission checks. */
  getPadMetaById(padId: number): Pad | null {
    return this.store.findPadMetaById(padId) || null;
  }

  private revokeUnlockTokensForPad(padId: number): void {
    for (const [token, entry] of this.unlockTokens) {
      if (entry.padId === padId) this.unlockTokens.delete(token);
    }
  }

  async getPad(userId: string | null, padId: number): Promise<Pad> {
    const pad = this.store.findPadById(padId);
    if (!pad) throw NotFoundError('Pad not found');
    if (!this.canAccessPad(userId, pad)) {
      throw ForbiddenError('Access denied');
    }
    return pad;
  }

  async getState(userId: string | null, unlockTokens: string[] = []) {
    const pads = this.store.findAllPadMetaWithHead();
    const grantedOwners = userId ? this.store.listGrantorCodesByGrantee(userId) : null;
    const accessiblePads = pads.filter(
      (p) =>
        !p.ownerUserId ||
        (userId !== null && (p.ownerUserId === userId || grantedOwners!.has(p.ownerUserId)))
    );
    const unlockedPadIds: number[] = [];
    const unlocked = new Set<number>();
    for (const p of accessiblePads) {
      if (!p.password || unlockTokens.some((t) => this.isValidUnlockToken(t, p.id))) {
        unlockedPadIds.push(p.id);
        unlocked.add(p.id);
      }
    }

    const padFiles = this.store.findFilesByPadIds(unlockedPadIds);
    const visiblePadFiles = userId ? padFiles : padFiles.filter((f) => !f.ownerUserId);
    const orphanFiles = this.store.findFilesWithoutPad();
    let files: FileInfo[];
    if (orphanFiles.length === 0) {
      files = visiblePadFiles;
    } else {
      const visibleOrphans = orphanFiles.filter(
        (f) => !f.ownerUserId || (userId !== null && f.ownerUserId === userId)
      );
      files =
        visibleOrphans.length === 0
          ? visiblePadFiles
          : [...visiblePadFiles, ...visibleOrphans].sort((a, b) => b.createdAt - a.createdAt);
    }
    return {
      // The title follows the same reveal rule as the files: it is derived
      // from the body, so a locked pad's stays hidden until it is unlocked.
      pads: accessiblePads.map((pad) => ({
        ...this.padMeta(pad),
        title: unlocked.has(pad.id) ? this.titleOf(pad) : null,
        explicitTitle: unlocked.has(pad.id) ? pad.title : null,
        folder: unlocked.has(pad.id) ? (pad.folder ?? null) : null,
        tags: unlocked.has(pad.id) ? (pad.tags ?? []) : [],
        pinned: unlocked.has(pad.id) ? Boolean(pad.pinned) : false,
      })),
      files,
      userCode: userId || null,
    };
  }

  /**
   * Full-text search over the pads the caller may read (R8).
   *
   * Tokens of ≥3 unicode chars go through FTS5 MATCH (trigram already gives
   * substring semantics; FTS5 prefix syntax matches NOTHING under trigram).
   * Tokens of 1–2 chars (common 2-char CJK words) cannot be represented by
   * trigram and filter via LIKE. Snippets use the U+E000/U+E001 delimiters the
   * client escapes and re-wraps — never raw HTML.
   *
   * The candidate pad set is resolved BEFORE the queries run: both queries cap
   * at 20 results in SQL, and a cap that precedes the permission filter hides
   * a user's own pads whenever twenty better-ranked pads belong to someone
   * else. With the id filter in the query the cap counts only results the
   * caller can actually open.
   */
  search(
    userId: string | null,
    rawQuery: string,
    unlockTokens: string[] = []
  ): Array<{
    id: number;
    title?: string | null;
    kind?: string;
    content?: string;
    snippet?: string;
  }> {
    const raw = String(rawQuery || '')
      .replace(/[\u0000-\u001f\u007f]/g, ' ')
      .trim()
      .slice(0, 200);
    if (!raw) return [];
    const results: Array<{
      id: number;
      title?: string | null;
      kind?: string;
      content?: string;
      snippet?: string;
    }> = [];

    // A purely numeric query that names an accessible pad surfaces that pad
    // first (direct hit). Existence of an accessible pad is no secret —
    // /api/state already lists it (locked pads included, with hasPassword) —
    // and the entry carries no body content.
    // Accessible AND unlocked for this request. A public pad with a password
    // is "accessible" (it shows in the sidebar with hasPassword) but its body
    // must not leak through search without a valid unlock token. The rows
    // carry the start of each body so a hit can be labelled with its title —
    // revealable here because the pad has just passed the unlock check.
    const grantedOwners = userId ? this.store.listGrantorCodesByGrantee(userId) : null;
    const accessible = this.store
      .findAllPadMetaWithHead()
      .filter(
        (pad) =>
          !pad.ownerUserId ||
          (userId !== null && (pad.ownerUserId === userId || grantedOwners!.has(pad.ownerUserId)))
      );
    const readable = new Map(
      accessible
        .filter(
          (pad) =>
            !pad.password || unlockTokens.some((token) => this.isValidUnlockToken(token, pad.id))
        )
        .map((pad) => [pad.id, pad])
    );
    const rawTokens = raw.split(/\s+/).filter(Boolean);
    const tagFilters: string[] = [];
    let folderFilter: string | null = null;
    const textTokens: string[] = [];
    for (const token of rawTokens) {
      const lower = token.toLowerCase();
      if (lower.startsWith('tag:') && token.length > 4) {
        const tag = token.slice(4).replace(/^#+/, '').trim().toLowerCase();
        if (tag) tagFilters.push(tag);
        continue;
      }
      if (lower.startsWith('folder:') && token.length > 7) {
        folderFilter = token.slice(7).trim().toLowerCase();
        continue;
      }
      textTokens.push(token);
    }

    const hasMetaFilter = tagFilters.length > 0 || folderFilter !== null;
    if (!hasMetaFilter && /^\d+$/.test(raw)) {
      const pad = accessible.find(({ id }) => id === Number(raw));
      if (pad)
        results.push({
          id: pad.id,
          kind: 'pad-id',
          title: readable.has(pad.id) ? this.titleOf(pad) : null,
        });
    }

    const filteredPads = [...readable.values()].filter((pad) => {
      if (tagFilters.length > 0) {
        const lowerTags = new Set((pad.tags || []).map((t) => t.toLowerCase()));
        if (!tagFilters.every((tf) => lowerTags.has(tf))) return false;
      }
      if (folderFilter !== null) {
        const f = (pad.folder || '').toLowerCase();
        if (folderFilter === 'none' || folderFilter === '未分组') {
          if (f !== '') return false;
        } else if (f !== folderFilter) {
          return false;
        }
      }
      return true;
    });

    const padIds = filteredPads.map((p) => p.id);
    if (padIds.length === 0) return results;

    if (hasMetaFilter && textTokens.length === 0) {
      const sorted = [...filteredPads].sort(
        (a, b) => Number(b.pinned) - Number(a.pinned) || a.id - b.id
      );
      for (const pad of sorted.slice(0, 20)) {
        results.push({
          id: pad.id,
          title: this.titleOf(pad),
          kind: 'meta-filter',
        });
      }
      return results;
    }

    const words = textTokens.slice(0, 10);
    if (words.length === 0) return results;
    const long = words.filter((w) => Array.from(w).length >= 3);
    const short = words.filter((w) => Array.from(w).length < 3);

    let rows: SearchRow[] = [];
    if (long.length > 0) {
      try {
        rows = this.store.searchPads(
          long.map((t) => `"${t.replace(/"/g, '""')}"`).join(' AND '),
          padIds,
          short
        );
      } catch (err) {
        logger.warn({ err }, 'FTS5 search failed, returning empty match set');
        rows = [];
      }
    } else {
      rows = this.store.searchPadsLike(short, padIds);
    }
    for (const r of rows) {
      results.push({
        id: r.id,
        title: this.titleOf(readable.get(r.id)!),
        content: r.content,
        snippet: r.snippet,
      });
    }
    return results;
  }

  // Returns a result object so callers (ws/index.ts) can distinguish success
  // from failure and send an appropriate ack/nack to the sender. On failure,
  // `pad` carries the authoritative server state so the client can reset its
  // shadow and avoid permanent divergence. Always returns a structured result
  // (never null): missing pad / access denied / locked all use { ok:false, ... }.
  applyPatch(
    userId: string | null,
    padId: number,
    patchText: string,
    excludeWsId: string | null,
    operationId: string | null = null,
    baseVersion: number | null = null,
    unlockToken: string | null = null
  ) {
    const pad = this.store.findPadById(padId);
    if (!pad) {
      logger.warn('applyPatch: pad not found', { padId });
      return { ok: false, notFound: true, pad: null };
    }
    if (!this.canAccessPad(userId, pad)) {
      logger.warn('applyPatch: access denied', { padId, userId });
      return { ok: false, denied: true, pad };
    }
    // Re-check the pad lock on every write. Connection-time auth is not enough:
    // the unlock token may expire (8h TTL) or be revoked by a password change
    // while this socket is still open.
    if (pad.password && !this.isValidUnlockToken(unlockToken, padId)) {
      logger.warn('applyPatch: pad locked / unlock token invalid', { padId, userId });
      return { ok: false, locked: true, pad };
    }

    const receiptKey = operationId ? `${padId}:${userId ?? 'anon'}:${operationId}` : null;
    if (receiptKey) {
      const receipt = this.patchReceipts.get(receiptKey);
      if (receipt) {
        if (Date.now() <= receipt.expires) {
          if (pad.textVersion === receipt.resultVersion) {
            return { ok: true, duplicate: true, pad };
          }
          // Another peer updated the pad after the ack was lost; force client
          // resync instead of echoing the newer version as this op's ack.
          return { ok: false, pad };
        }
        this.patchReceipts.delete(receiptKey);
      }
    }

    // A patch is only safe against the document version it was diffed from.
    // Reject stale patches so the client can merge its intended full text via
    // the conditional HTTP path instead of applying an operation to a
    // different document and silently overwriting a concurrent edit.
    //
    // `baseVersion` is therefore MANDATORY, not optional. Previously the whole
    // check was skipped when the field was absent, which made the concurrency
    // control opt-in: any non-conforming (or malicious) client could disable
    // it by simply omitting one field and then apply a diff against whatever
    // the server happens to hold right now, silently clobbering a concurrent
    // edit. The server cannot infer a base version, so an undeclared write
    // must be rejected rather than guessed at.
    if (baseVersion == null) {
      return { ok: false, missingBaseVersion: true, pad };
    }

    const dmp = this.getDmp();
    let patches;
    try {
      patches = dmp.patch_fromText(patchText);
    } catch (e) {
      logger.warn('applyPatch: malformed patch', { padId, error: (e as Error).message });
      return { ok: false, pad };
    }
    if (!Array.isArray(patches) || patches.length === 0) {
      return { ok: false, pad };
    }

    let nextText: string;
    let outboundPatchText = patchText;
    let rebased = false;

    if (pad.textVersion === baseVersion) {
      const [appliedText, results] = dmp.patch_apply(patches, pad.text);
      if (!Array.isArray(results) || results.some((r: boolean) => !r) || appliedText === pad.text) {
        logger.warn('applyPatch: patch_apply failed', { padId, results });
        return { ok: false, pad };
      }
      nextText = appliedText;
    } else if (baseVersion < pad.textVersion) {
      const baseText = this.recentVersions.get(padId)?.get(baseVersion);
      if (baseText === undefined) {
        return { ok: false, pad };
      }
      const [clientText, results] = dmp.patch_apply(patches, baseText);
      if (!Array.isArray(results) || results.some((r: boolean) => !r) || clientText === baseText) {
        return { ok: false, pad };
      }
      const transformed = rebaseDisjoint(dmp, baseText, pad.text, clientText);
      if (!transformed) {
        return { ok: false, pad };
      }
      nextText = transformed.mergedText;
      outboundPatchText = transformed.serverPatchText;
      rebased = true;
    } else {
      return { ok: false, pad };
    }

    if (nextText.length > 100000) {
      logger.warn('applyPatch: resulting text exceeds 100000 char limit', {
        padId,
        length: nextText.length,
      });
      return { ok: false, tooLarge: true, pad };
    }

    this.recordVersionSnapshot(padId, pad.textVersion, pad.text);
    const updated = this.store.updatePadText(padId, nextText);
    if (!updated) {
      logger.warn('applyPatch: updatePadText returned null', { padId });
      return { ok: false, pad };
    }
    this.versionService.maybeSnapshot(updated, userId);
    this.announceTitleIfChanged(updated);

    if (receiptKey) {
      this.patchReceipts.delete(receiptKey);
      this.patchReceipts.set(receiptKey, {
        padId,
        resultVersion: updated.textVersion,
        expires: Date.now() + 24 * 60 * 60 * 1000,
      });
      while (this.patchReceipts.size > 10000) {
        const oldest = this.patchReceipts.keys().next().value;
        if (!oldest) break;
        this.patchReceipts.delete(oldest);
      }
    }

    this.broadcast.toPad(
      padId,
      {
        type: 'patch',
        padId,
        data: outboundPatchText,
        textVersion: updated.textVersion,
        senderId: excludeWsId || null,
        operationId: operationId || undefined,
      },
      excludeWsId
    );
    return { ok: true, rebased, pad: updated };
  }

  async updateText(
    userId: string | null,
    padId: number,
    text: string,
    excludeWsId: string | null,
    baseVersion: number | null = null,
    isAdminUser = false
  ) {
    // The version check needs only the meta columns — dragging the full body
    // out of SQLite just to compare one integer made every full-text save pay
    // for 100KB it never read. The conflict path is the exception: the client
    // merges against the authoritative body, so it fetches the full pad then.
    const pad = this.store.findPadMetaById(padId);
    if (!pad) throw NotFoundError('Pad not found');
    if (!isAdminUser && !this.canAccessPad(userId, pad)) throw ForbiddenError('Access denied');
    // Pad lock is enforced by requirePadUnlock on the HTTP routes that call this.

    // Conditional update: the HTTP full-text fallback only overwrites when the
    // client's base version still matches the server's. A mismatch means
    // another client edited in the meantime — blindly overwriting would erase
    // their work, so we report a conflict and let the client merge instead.
    //
    // As on the patch path, `baseVersion` is MANDATORY: omitting it used to
    // skip this guard entirely, turning a full-text PUT into an unconditional
    // overwrite of the whole pad. An undeclared write is treated as a
    // conflict so the client takes its existing resync-and-merge path.
    if (baseVersion == null || pad.textVersion !== baseVersion) {
      const full = this.store.findPadById(padId);
      return { ok: false, conflict: true, pad: full || pad };
    }

    const prevFull = this.store.findPadById(padId);
    if (prevFull) this.recordVersionSnapshot(padId, prevFull.textVersion, prevFull.text);

    const updated = this.store.updatePadText(padId, text);
    if (!updated) throw NotFoundError('Pad not found');
    // Throttled revision snapshot (R1) — same contract as the patch path.
    this.versionService.maybeSnapshot(updated, userId);
    // A write to the first line renames an unnamed pad for everyone looking at it.
    this.announceTitleIfChanged(updated);
    this.broadcast.toPad(
      padId,
      {
        type: 'text-update',
        padId: pad.id,
        text: updated.text,
        textVersion: updated.textVersion,
      },
      excludeWsId
    );
    return updated;
  }

  async createPad(userId: string | null) {
    if (this.store.countPads() >= MAX_PADS) {
      throw BadRequestError(`Maximum ${MAX_PADS} pads reached`);
    }
    if (this.store.listTrashMeta().length >= MAX_PADS * 2) {
      throw BadRequestError(`Trash limit reached (${MAX_PADS * 2} pads)`);
    }
    const pad = this.store.createPad({
      ownerUserId: userId || null,
      creatorCode: userId || null,
    });
    // First-version anchor (R1): every pad starts with a revision at
    // textVersion 0, so "roll back to the very beginning" always exists and
    // the throttle bookkeeping starts from a known point.
    this.versionService.forceSnapshot(pad, userId || null);
    this.broadcastPadEvent(pad, { type: 'pad-created', pad: this.padMeta(pad) });
    return pad;
  }

  async setPassword(
    userId: string | null,
    isAdminUser: boolean,
    padId: number,
    newPassword: string | null,
    currentPassword: string | null,
    unlockToken: string | null,
    excludeWsId: string | null
  ) {
    const pad = this.store.findPadById(padId);
    if (!pad) throw NotFoundError('Pad not found');

    if (!this.canManagePad(userId, isAdminUser, pad)) {
      if (!userId) throw UnauthorizedError('Authentication required');
      throw ForbiddenError('Access denied');
    }

    // If pad has a password, require current password OR valid unlock token
    if (pad.password) {
      const hasValidToken = unlockToken && this.isValidUnlockToken(unlockToken, pad.id);
      if (!hasValidToken) {
        if (!currentPassword) throw ForbiddenError('Current password incorrect');
        const valid = await verifyPassword(currentPassword, pad.password);
        if (!valid) throw ForbiddenError('Current password incorrect');
      }
    }

    const hash = newPassword ? await hashPassword(newPassword) : null;
    if (newPassword && !hash) throw BadRequestError('Invalid password');

    const updated = this.store.updatePadPassword(padId, hash, pad.password);
    if (!updated) {
      if (this.store.findPadMetaById(padId)) {
        throw new AppError('Pad password changed concurrently', 409, 'CONFLICT');
      }
      throw NotFoundError('Pad not found');
    }

    this.revokeUnlockTokensForPad(padId);
    this.clearRecentVersions(padId);

    let newToken = null;
    const clients = this.getPadClients ? this.getPadClients(padId) : undefined;
    if (updated.password) {
      newToken = this.createUnlockToken(padId);
      if (clients) {
        for (const ws of Array.from(clients) as CoMarkWebSocket[]) {
          if (excludeWsId && ws.clientId === excludeWsId) {
            ws.unlockToken = newToken;
            continue;
          }
          // safeClose, never ws.close (AGENTS.md): a reason over 123 bytes
          // makes `ws` throw synchronously, with no net below it here.
          safeClose(ws, 4403, 'Pad locked');
        }
      }
    } else if (clients) {
      for (const ws of Array.from(clients) as CoMarkWebSocket[]) {
        ws.unlockToken = null;
      }
    }

    this.broadcastPadEvent(updated, { type: 'pad-updated', pad: this.padMeta(updated) });
    return { ok: true, hasPassword: !!updated.password, token: newToken };
  }

  /**
   * Soft delete (R4): the pad moves to the trash instead of being destroyed.
   *
   * Everything destructive about the old hard delete is deferred to the trash
   * purge: file rows, disk unlinks, FTS cleanup via the `pad_ad` trigger and
   * file-reference edges via `pad_frd` all happen at PURGE time now. A
   * soft-deleted pad keeps its row, id, version, attachments and revision
   * history so a restore is byte-identical (R5).
   */
  async deletePad(userId: string | null, isAdminUser: boolean, padId: number) {
    const pad = this.store.findPadById(padId);
    if (!pad) throw NotFoundError('Pad not found');

    if (!this.canManagePad(userId, isAdminUser, pad)) {
      throw ForbiddenError('Access denied');
    }

    // Zero pads is a valid state: a fresh install no longer seeds a public
    // Pad #1, so there is nothing that must be kept alive.

    // Final snapshot (R4): the trash holds the exact pre-delete body, so a
    // restored pad carries its last state in the history panel too.
    this.versionService.forceSnapshot(pad, userId);

    this.store.softDeletePad(padId, Date.now());
    this.clearRecentVersions(padId);
    this.announcedTitles.delete(padId);
    this.lastTitleHeads.delete(padId);
    clearTimeout(this.titleTimers.get(padId));
    this.titleTimers.delete(padId);

    // Unlock tokens are cleared on trash: a restored pad must be re-unlocked
    // (§5.3 — tokens do not survive the trash round-trip).
    this.revokeUnlockTokensForPad(padId);

    this.broadcastPadEvent(pad, { type: 'pad-deleted', padId });
    return { ok: true, trashed: true };
  }

  // ── Revision history (R1-R3) ───────────────────────────────────────

  /** Authorize + list revision metadata (never bodies). */
  private async requireManageablePad(
    userId: string | null,
    isAdminUser: boolean,
    padId: number
  ): Promise<Pad> {
    const pad = this.store.findPadMetaById(padId);
    if (!pad) throw NotFoundError('Pad not found');
    if (!this.canManagePad(userId, isAdminUser, pad)) {
      throw ForbiddenError('Access denied');
    }
    return pad;
  }

  private withAuthorNames<T extends { authorCode: string | null }>(
    rows: T[]
  ): Array<T & { authorName: string | null }> {
    const names = new Map<string, string | null>();
    return rows.map((row) => {
      let authorName: string | null = null;
      if (row.authorCode) {
        if (!names.has(row.authorCode)) {
          const user = this.store.findUserByCode(row.authorCode);
          names.set(row.authorCode, user?.displayName ?? null);
        }
        authorName = names.get(row.authorCode) ?? null;
      }
      return { ...row, authorName };
    });
  }

  async listRevisions(
    userId: string | null,
    isAdminUser: boolean,
    padId: number
  ): Promise<Array<PadRevisionMeta & { authorName: string | null }>> {
    await this.requireManageablePad(userId, isAdminUser, padId);
    return this.withAuthorNames(this.store.listRevisions(padId));
  }

  async getRevision(
    userId: string | null,
    isAdminUser: boolean,
    padId: number,
    revisionId: number
  ) {
    await this.requireManageablePad(userId, isAdminUser, padId);
    const rev = this.store.findRevision(padId, revisionId);
    // Scoped lookup: a revision id from another pad reads as not-found, never
    // as a cross-pad body leak.
    if (!rev) throw new AppError('Revision not found', 404, 'revision-not-found');
    const [withName] = this.withAuthorNames([rev]);
    return { ...withName, charCount: rev.text.length };
  }

  /**
   * Roll back to a revision (R3). Ordered per §5.4: conflict check → forced
   * pre-rollback snapshot → conditional updateText → forced post-rollback
   * snapshot. A conflicting request has ZERO side effects — no snapshots, no
   * body change — because the version check happens before anything is written.
   */
  async restoreRevision(
    userId: string | null,
    isAdminUser: boolean,
    padId: number,
    revisionId: number,
    baseVersion: number,
    excludeWsId: string | null
  ) {
    const pad = await this.requireManageablePad(userId, isAdminUser, padId);
    const rev = this.store.findRevision(padId, revisionId);
    if (!rev) throw new AppError('Revision not found', 404, 'revision-not-found');

    // Mandatory baseVersion check (same contract as the HTTP text write): a
    // rollback is a full-body overwrite and must not clobber a concurrent edit.
    if (pad.textVersion !== baseVersion) {
      const full = this.store.findPadById(padId);
      return { ok: false, conflict: true, pad: full || pad };
    }

    const full = this.store.findPadById(padId);
    if (!full) throw NotFoundError('Pad not found');
    this.versionService.forceSnapshot(full, userId);

    const updated = await this.updateText(
      userId,
      padId,
      rev.text,
      excludeWsId,
      baseVersion,
      isAdminUser
    );
    if (updated && (updated as any).conflict) {
      // Raced between the pre-check and the write: report the conflict; the
      // only side effect is a faithful snapshot of the unchanged pad, which is
      // exactly what a snapshot taken now would have been anyway.
      return updated;
    }
    this.versionService.forceSnapshot(updated as Pad, userId);
    return { ok: true, textVersion: (updated as Pad).textVersion };
  }

  // ── Trash (R5/R6) ─────────────────────────────────────────────────

  async listTrash(userId: string | null, isAdminUser: boolean) {
    const ttlMs = TRASH_TTL_DAYS * 86400000;
    return this.store
      .listTrashMeta()
      .filter((p) => this.canManagePad(userId, isAdminUser, p))
      .map((p) => ({
        id: p.id,
        createdAt: p.createdAt,
        deletedAt: p.deletedAt,
        expiresAt: p.deletedAt != null ? p.deletedAt + ttlMs : null,
        hasPassword: !!p.password,
        charCount: p.charCount,
        title: p.password ? null : this.titleOf(p),
        folder: p.password ? null : (p.folder ?? null),
        tags: p.password ? [] : (p.tags ?? []),
        pinned: p.password ? false : Boolean(p.pinned),
      }));
  }

  private requireTrashedPad(userId: string | null, isAdminUser: boolean, padId: number) {
    const meta = this.store.findTrashPadMetaById(padId);
    if (!meta) throw NotFoundError('Pad not found');
    if (!this.canManagePad(userId, isAdminUser, meta)) {
      throw ForbiddenError('Access denied');
    }
    if (meta.deletedAt == null) {
      throw new AppError('Pad is not in the trash', 409, 'not-in-trash');
    }
    return meta;
  }

  async restoreTrashPad(userId: string | null, isAdminUser: boolean, padId: number) {
    this.requireTrashedPad(userId, isAdminUser, padId);
    if (this.store.countPads() >= MAX_PADS) {
      throw BadRequestError(`Maximum ${MAX_PADS} pads reached`);
    }
    const restored = this.store.restorePad(padId);
    if (!restored) throw new AppError('Pad is not in the trash', 409, 'not-in-trash');
    this.clearRecentVersions(padId);
    this.broadcastPadEvent(restored, { type: 'pad-restored', pad: this.padMeta(restored) });
    return { ok: true, pad: this.padMeta(restored) };
  }

  /**
   * Physical destruction shared by the trash purge and the TTL sweep: file DB
   * rows first, then the pad row (its triggers clear the FTS row and the file
   * references; revisions cascade). Disk unlinks run last via fs.promises so
   * a crash between DB and disk leaves harmless orphan files rather than
   * orphan DB rows pointing at missing data.
   */
  private async purgePadPhysically(
    padId: number
  ): Promise<{ purged: boolean; deletedFiles: number }> {
    clearTimeout(this.titleTimers.get(padId));
    this.titleTimers.delete(padId);
    const { purged, files: filesToDelete } = this.store.purgeTrashedPad(padId);
    if (!purged) return { purged: false, deletedFiles: 0 };
    for (const file of filesToDelete) {
      this.broadcast.toPad(padId, { type: 'file-deleted', padId, fileId: file.id });
    }
    this.announcedTitles.delete(padId);
    this.lastTitleHeads.delete(padId);
    this.clearRecentVersions(padId);
    await Promise.all(
      filesToDelete.map((file) => {
        try {
          return safeUnlink(resolveSafeFilePath(this.store.FILES_DIR, file.filename));
        } catch {
          return Promise.resolve();
        }
      })
    );
    return { purged: true, deletedFiles: filesToDelete.length };
  }

  async purgeTrashPad(userId: string | null, isAdminUser: boolean, padId: number) {
    const meta = this.requireTrashedPad(userId, isAdminUser, padId);
    const { purged, deletedFiles } = await this.purgePadPhysically(padId);
    if (!purged) throw new AppError('Pad is not in the trash', 409, 'not-in-trash');
    this.broadcastPadEvent(meta, { type: 'pad-deleted', padId });
    return { ok: true, deletedFiles };
  }

  /**
   * TTL sweep for the trash (R6): purge everything past TRASH_TTL_DAYS using
   * the same physical path as an explicit purge. DB work is synchronous per
   * pad; disk unlink is async (fs.promises) — never blocks the event loop.
   */
  async purgeExpiredTrash(ttlMs: number): Promise<number> {
    const expired = this.store.findExpiredTrash(ttlMs);
    let purgedCount = 0;
    for (const { id } of expired) {
      try {
        const res = await this.purgePadPhysically(id);
        if (res.purged) {
          purgedCount++;
          logger.info({ padId: id }, 'Trash TTL: purged expired pad');
        }
      } catch (err) {
        // One bad pad must not stop the sweep; it retries next interval.
        logger.warn({ err, padId: id }, 'Trash TTL purge failed');
      }
    }
    return purgedCount;
  }

  async unlockPad(userId: string | null, padId: number, password: string) {
    const pad = this.store.findPadById(padId);
    if (!pad) throw NotFoundError('Pad not found');
    if (!this.canAccessPad(userId, pad)) throw ForbiddenError('Access denied');
    if (!pad.password) return { ok: true, token: null };

    const isValid = await verifyPassword(password, pad.password);
    if (!isValid) throw ForbiddenError('Wrong password');

    // Re-check after async scrypt: password changes / trashing / grant revokes
    // in the interim must prevent issuing an unlock token from stale state.
    const latest = this.store.findPadById(padId);
    if (!latest) throw NotFoundError('Pad not found');
    if (!this.canAccessPad(userId, latest)) throw ForbiddenError('Access denied');
    if (latest.password !== pad.password) throw ForbiddenError('Wrong password');

    const token = this.createUnlockToken(padId);
    return { ok: true, token };
  }

  getCleanupTimer() {
    return this.unlockCleanupTimer;
  }

  /** Clear pending debounced title-broadcast timers on shutdown. */
  clearTitleTimers() {
    for (const timer of this.titleTimers.values()) {
      clearTimeout(timer);
    }
    this.titleTimers.clear();
  }
}

export = PadService;
