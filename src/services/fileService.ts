'use strict';

import type { DataStore, Broadcast, FileInfo, Pad } from '../types';
const path = require('path');
const fs = require('fs');
let busboyModule: any = null;
const { NotFoundError, ForbiddenError, BadRequestError } = require('../utils/errors');
const {
  canAccessPad,
  canAccessFile: authCanAccessFile,
  canManagePad,
  canModifyFile,
  resolveFileOwner,
} = require('../utils/auth');
const { generateId } = require('../utils/crypto');
const {
  formatBytes,
  downloadBasename,
  safeUnlink,
  resolveSafeFilePath,
  safeDiskName,
} = require('../utils/file');
const { MAX_FILE_BYTES, MAX_STORAGE_BYTES } = require('../config');
const logger = require('../utils/logger');
const { extractPadTokens, hasValidUnlockToken } = require('../middlewares/security');
const storageQuota = require('./storageQuota');

// A pad is public when it has neither an owner nor a creator code — accessible
// to anyone. Centralized here so the same definition is reused everywhere.
function isPublicPad(pad: Pad): boolean {
  return !pad.ownerUserId && !pad.creatorCode;
}

class FileService {
  store: DataStore;
  broadcast: Broadcast;
  padService: { isValidUnlockToken(token: unknown, padId: number): boolean } | null;

  constructor(
    store: DataStore,
    broadcast: Broadcast,
    padService: { isValidUnlockToken(token: unknown, padId: number): boolean } | null
  ) {
    this.store = store;
    this.broadcast = broadcast;
    this.padService = padService || null;
  }

  _hasAccessGrant(grantor: string | null, grantee: string | null): boolean {
    return this.store.hasAccessGrant(grantor, grantee);
  }

  canAccessPad(userId: string | null, pad: Pad): boolean {
    return canAccessPad(userId, pad, this._hasAccessGrant.bind(this));
  }

  canAccessFile(userId: string | null, file: FileInfo): boolean {
    return authCanAccessFile(
      userId,
      file,
      this.store.findPadById.bind(this.store),
      this._hasAccessGrant.bind(this)
    );
  }

  canManagePad(userId: string | null, isAdminUser: boolean, pad: Pad): boolean {
    return canManagePad(userId, isAdminUser, pad);
  }

  getFileById(fileId: string): FileInfo | null {
    return this.store.findFileById(fileId) || null;
  }

  async upload(req: any, res: any) {
    const contentType = req.headers['content-type'] || '';
    if (!contentType.startsWith('multipart/form-data')) {
      throw BadRequestError('multipart/form-data required');
    }

    busboyModule ??= require('busboy');
    let busboy;
    try {
      busboy = busboyModule({
        headers: req.headers,
        defParamCharset: 'utf8',
        limits: { files: 1, fileSize: MAX_FILE_BYTES, fields: 8, parts: 9 },
      });
    } catch {
      throw BadRequestError('Invalid multipart form data');
    }

    let excludeWsId: string | undefined = undefined;
    let padIdField: number | null = null;
    let fileInfo: import('../types').FileInfo | null = null;
    let filePath: string | null = null;
    // Uploads stream into a `.part` sibling and are renamed into place only
    // after the stream finishes, so a concurrent lister/downloader can never
    // observe a half-written file (rename is atomic on the same filesystem).
    let partPath: string | null = null;
    // True once the `files` row exists. From that point the on-disk file is
    // owned by the store and must survive even if cleanup runs.
    let committed = false;
    let writeStream: ReturnType<typeof fs.createWriteStream> | null = null;
    let writeStreamOpened = false;
    let fileWritePromise: Promise<void> | null = null;
    let fileSeen = false;
    let fileLimitReached = false;
    let streamQuotaExceeded = false;
    let finished = false;
    let aborted = false;
    let busboyFinished = false;
    let uploadAccessDenied = false;

    const cleanupPartialFile = () => {
      const ws = writeStream;
      const savedPart = partPath;
      if (ws) {
        if (!writeStreamOpened && savedPart) {
          // Ensure a delayed async fs.open cannot leave behind a 0-byte `.part`.
          ws.once('open', () => {
            try {
              ws.destroy();
            } catch {}
            void safeUnlink(savedPart);
          });
        }
        ws.destroy();
        writeStream = null;
      }
      // Two shapes of leftover, and both are invisible to TTL cleanup (which
      // only walks the `files` table): the `.part` temp file before the
      // rename, and the promoted file after it but before the DB row. Leaving
      // the second behind is what made rejected uploads accumulate on disk.
      const stalePaths = [partPath, committed ? null : filePath];
      partPath = null;
      filePath = null;
      for (const stale of stalePaths) {
        // Fire-and-forget: callers are synchronous busboy event handlers, and
        // safeUnlink swallows ENOENT, so no existsSync probe is needed.
        if (stale) void safeUnlink(stale);
      }
    };

    const fail = (status: number, error: string) => {
      if (finished || res.headersSent) return;
      finished = true;
      cleanupPartialFile();
      res.status(status).json({ error });
    };

    // Detect a genuine client-side abort. `req.on('aborted')` has been deprecated
    // since Node 16; the supported replacement is `req.on('close')` combined with
    // a check that the request body was NOT fully received (`req.complete`). We
    // must NOT key off `req.destroyed`, which also becomes true during the normal
    // end-of-request teardown once the body has been read — larger multipart
    // bodies make `close` fire (with destroyed=true) before busboy's `finish`, so
    // the old check aborted valid uploads mid-write and the request hung forever
    // waiting on a write promise that never settled.
    req.on('close', () => {
      if (req.complete) return; // body fully received → normal completion, not an abort
      if (!finished && !busboyFinished) {
        aborted = true;
        cleanupPartialFile();
      }
    });

    busboy.on('field', (name: string, value: string) => {
      if (name === '_wsId') excludeWsId = String(value || '');
      if (name === 'padId') padIdField = Number(value) || null;
    });

    busboy.on('filesLimit', () => fail(400, 'Only one file allowed'));
    busboy.on('partsLimit', () => fail(400, 'Too many form parts'));

    busboy.on(
      'file',
      (name: string, file: any, info: { filename: string; mimeType: string; encoding: string }) => {
        if (name !== 'file' || fileSeen) {
          file.resume();
          return;
        }
        fileSeen = true;

        const originalName = downloadBasename(info.filename, '');
        if (!originalName) {
          file.resume();
          return;
        }

        const id = generateId();
        const filename = safeDiskName(id, originalName);
        filePath = path.join(this.store.FILES_DIR, filename);
        partPath = `${filePath}.part`;

        // Early access check (best-effort when padId precedes file part)
        if (padIdField !== null) {
          const earlyPad = this.store.findPadById(padIdField);
          if (earlyPad && !this.canAccessPad(req.userId, earlyPad)) {
            uploadAccessDenied = true;
            file.resume();
            return;
          }
        }
        const baseGlobalUsed = storageQuota.used(this.store.sumFileBytes());

        fileInfo = {
          id,
          filename,
          originalName,
          size: 0,
          mimeType: (info.mimeType || 'application/octet-stream').toLowerCase(),
          createdAt: Date.now(),
          ownerUserId: null,
          padId: 1,
        } as import('../types').FileInfo;

        writeStream = fs.createWriteStream(partPath, { flags: 'wx' });
        writeStream.once('open', () => {
          writeStreamOpened = true;
        });
        fileWritePromise = new Promise((resolve, reject) => {
          writeStream.on('finish', resolve);
          writeStream.on('error', reject);
          file.on('error', reject);
        });
        fileWritePromise.catch(() => {});

        file.on('limit', () => {
          fileLimitReached = true;
          if (writeStream) writeStream.destroy(new Error('File too large'));
        });

        file.pipe(writeStream);
        file.on('data', (chunk: Buffer) => {
          if (fileInfo) {
            fileInfo.size += chunk.length;
            if (!streamQuotaExceeded && baseGlobalUsed + fileInfo.size > MAX_STORAGE_BYTES) {
              streamQuotaExceeded = true;
              file.unpipe(writeStream);
              file.resume();
              if (writeStream) writeStream.destroy(new Error('Storage quota exceeded'));
            }
          }
        });
      }
    );

    busboy.on('error', () => fail(400, 'Invalid multipart form data'));

    busboy.on('finish', async () => {
      try {
        busboyFinished = true;
        if (finished || aborted) return;
        if (uploadAccessDenied) {
          finished = true;
          if (!res.headersSent) res.status(403).json({ error: 'Access denied' });
          return;
        }
        if (!fileSeen || !fileInfo) return fail(400, 'file required');
        if (fileLimitReached)
          return fail(413, `File too large (max ${formatBytes(MAX_FILE_BYTES)})`);
        if (streamQuotaExceeded) return fail(413, 'Storage quota exceeded');

        try {
          await fileWritePromise;
        } catch (err) {
          if (finished || aborted) return;
          if (fileLimitReached)
            return fail(413, `File too large (max ${formatBytes(MAX_FILE_BYTES)})`);
          if (streamQuotaExceeded) return fail(413, 'Storage quota exceeded');
          logger.error({ err }, 'Failed to save upload');
          return fail(500, 'Failed to save upload');
        }

        if (finished || aborted) return;

        // Resolve + authorize BEFORE promoting the temp file.
        //
        // Ordering is a security property, not a style choice. Once renamed, the
        // bytes sit on disk with no `files` row, and TTL cleanup only walks that
        // table — so any rejection after the rename leaves a file nothing will
        // ever collect. An unauthenticated client could then fill the disk
        // (100MB per request, 20 uploads / 15min per IP) by uploading to a pad id
        // that does not exist, or to a pad it cannot access.
        //
        // This must also run after busboy has finished: the `padId` field may
        // arrive *after* the file part, so the early check in the `file` handler
        // is best-effort only and this one is authoritative.
        const targetPadId = padIdField || this.store.findAllPadMeta()[0]?.id || 1;
        const targetPad = this.store.findPadById(targetPadId);
        if (!targetPad) return fail(404, 'Pad not found');

        // Authoritative access check
        if (!this.canAccessPad(req.userId, targetPad)) return fail(403, 'Access denied');

        // Pad lock check — header only (query tokens land in access / proxy logs).
        // Use shared extractPadTokens so comma-separated multi-token headers work.
        if (
          targetPad.password &&
          (!this.padService ||
            !hasValidUnlockToken(this.padService, extractPadTokens(req), targetPad.id))
        ) {
          return fail(403, 'Pad locked');
        }

        // ── Storage quota ────────────────────────────────────────────
        const incomingSize = fileInfo ? fileInfo.size : 0;
        const quotaOwner = resolveFileOwner(req.userId, targetPad);
        let releaseQuota: () => void;
        try {
          releaseQuota = storageQuota.reserveChecked(this.store, incomingSize, quotaOwner);
        } catch (err: any) {
          if (err?.code === 'STORAGE_QUOTA') return fail(413, err.message);
          throw err;
        }
        try {
          // Promote the completed `.part` file to its final name.
          if (!partPath || !filePath) return fail(500, 'Upload target missing');
          try {
            await fs.promises.rename(partPath, filePath);
            partPath = null;
          } catch (err) {
            logger.error({ err }, 'Failed to finalize upload');
            return fail(500, 'Failed to save upload');
          }

          if (finished || aborted) return cleanupPartialFile();

          // Re-check pad existence, access & lock synchronously after async rename
          // so concurrent trashing/locking cannot produce orphan file rows.
          const confirmedPad = this.store.findPadById(targetPadId);
          if (!confirmedPad) return fail(404, 'Pad not found');
          if (!this.canAccessPad(req.userId, confirmedPad)) return fail(403, 'Access denied');
          if (
            confirmedPad.password &&
            (!this.padService ||
              !hasValidUnlockToken(this.padService, extractPadTokens(req), confirmedPad.id))
          ) {
            return fail(403, 'Pad locked');
          }

          if (!fileInfo) return fail(500, 'File info missing');
          const finalInfo = fileInfo as import('../types').FileInfo;
          finalInfo.ownerUserId = quotaOwner;
          finalInfo.padId = targetPadId;

          this.store.createFile(finalInfo);
          committed = true;
          // The row is in the table, so it accounts for its own bytes from here
          // on. Releasing before any await keeps the accounting exact — a
          // concurrent upload sees either the reservation or the row, never both.
          releaseQuota();
          this.broadcast.toPad(
            finalInfo.padId,
            { type: 'file-added', padId: finalInfo.padId, file: finalInfo },
            excludeWsId,
            finalInfo.ownerUserId ? (ws) => Boolean(ws.userId) : undefined
          );
          finished = true;
          if (!res.headersSent) res.json(finalInfo);
        } finally {
          // Idempotent: a no-op once the upload committed above.
          releaseQuota();
        }
      } catch (err) {
        logger.error({ err }, 'Upload finalize failed');
        fail(500, 'Failed to save upload');
      }
    });

    req.pipe(busboy);
  }

  async downloadFile(
    userId: string | null,
    fileId: string,
    unlockTokens: string[] = []
  ): Promise<{ file: FileInfo; filepath: string }> {
    const file = this.store.findFileById(fileId);
    if (!file) throw NotFoundError('File not found');
    if (!this.canAccessFile(userId, file)) throw NotFoundError('File not found');
    // Do not coerce missing padId to 1 — that mis-attributes lock checks.
    if (file.padId == null) throw NotFoundError('File not found');
    const pad = this.store.findPadById(file.padId);
    if (!pad) throw NotFoundError('File not found');
    if (
      pad.password &&
      (!this.padService || !hasValidUnlockToken(this.padService, unlockTokens, pad.id))
    ) {
      throw ForbiddenError('Pad locked');
    }
    const filepath = resolveSafeFilePath(this.store.FILES_DIR, file.filename);
    return { file, filepath };
  }

  async deleteFile(
    userId: string | null,
    isAdminUser: boolean,
    fileId: string,
    excludeWsId: string | undefined
  ) {
    const file = this.store.findFileById(fileId);
    if (!file) throw NotFoundError('File not found');
    if (file.padId == null) throw NotFoundError('File not found');

    const pad = this.store.findPadById(file.padId);
    if (!pad) throw NotFoundError('Pad not found');

    // Permission check — ownership / pad-manage / authenticated legacy upload.
    if (!canModifyFile(userId, isAdminUser, file, pad)) {
      throw ForbiddenError('Access denied');
    }

    const filepath = resolveSafeFilePath(this.store.FILES_DIR, file.filename);
    this.store.removeFile(fileId);
    // Awaited so the response reflects the file actually being gone; async
    // unlink instead of unlinkSync keeps disk I/O off the event loop.
    await safeUnlink(filepath);
    this.broadcast.toPad(
      file.padId,
      { type: 'file-deleted', padId: file.padId, fileId },
      excludeWsId
    );
    return { ok: true };
  }

  async clearFiles(
    userId: string | null,
    isAdminUser: boolean,
    padId: number,
    excludeWsId: string | undefined
  ) {
    const pad = this.store.findPadById(padId);
    if (!pad) throw NotFoundError('Pad not found');

    const padIsPublic = isPublicPad(pad);
    if (!padIsPublic) {
      // Owned pad: only a pad manager (owner/admin) may clear.
      if (!this.canManagePad(userId, isAdminUser, pad)) {
        throw ForbiddenError('Access denied');
      }
    } else if (!userId && !isAdminUser) {
      throw ForbiddenError('Access denied');
    }

    // A public pad has no owner who could authorize a bulk delete, so scope
    // the wipe to the caller's own files (plus unowned legacy ones). Letting
    // any authenticated identity clear the whole pad turned one registration
    // into a way to destroy every other user's uploads.
    // Targeted lookup: only this pad's rows, not every file in the instance.
    let toDelete = this.store.findFilesByPadId(padId);
    if (padIsPublic && !isAdminUser) {
      toDelete = toDelete.filter((f) => !f.ownerUserId || f.ownerUserId === userId);
    }
    // Remove DB rows first so a crash between DB and disk leaves orphan
    // files (harmless) rather than orphan DB rows pointing to missing files.
    if (toDelete.length > 0) {
      this.store.removeFilesMany(toDelete.map((f) => f.id));
    }
    for (const file of toDelete) {
      this.broadcast.toPad(padId, { type: 'file-deleted', padId, fileId: file.id }, excludeWsId);
    }
    // Disk cleanup after DB is consistent; safeUnlink swallows ENOENT.
    await Promise.all(
      toDelete.map((file) => {
        try {
          return safeUnlink(resolveSafeFilePath(this.store.FILES_DIR, file.filename));
        } catch {
          return Promise.resolve();
        }
      })
    );
    return { ok: true, cleared: toDelete.length };
  }
}

export = FileService;
