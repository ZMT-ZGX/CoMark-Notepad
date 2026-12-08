'use strict';

import type { DataStore, Broadcast, FileInfo } from '../types';
const path = require('path');
const fs = require('fs');
const { Worker } = require('worker_threads');
const {
  AppError,
  NotFoundError,
  ForbiddenError,
  BadRequestError,
  ConflictError,
  ServiceUnavailableError,
  RequestTimeoutError,
} = require('../utils/errors');
const { generateId } = require('../utils/crypto');
const {
  canAccessFile: authCanAccessFile,
  canModifyFile,
  resolveFileOwner,
} = require('../utils/auth');
const {
  CONVERT_MAX_BYTES,
  CONVERT_TIMEOUT_MS,
  CONVERT_MAX_CONCURRENT,
  CONVERT_WORKER_HEAP_MB,
  CONVERTIBLE_EXTS,
  CONVERT_FEATURES,
} = require('../config');
const logger = require('../utils/logger');
const { safeUnlink, resolveSafeFilePath, safeDiskName } = require('../utils/file');
const { hasValidUnlockToken } = require('../middlewares/security');
const storageQuota = require('./storageQuota');

class ConvertService {
  store: DataStore;
  broadcast: Broadcast;
  convertingFiles: Set<string>;
  activeConverts: number;

  constructor(store: DataStore, broadcast: Broadcast) {
    this.store = store;
    this.broadcast = broadcast;
    this.convertingFiles = new Set();
    this.activeConverts = 0;
  }

  getCapabilities() {
    return {
      extensions: CONVERTIBLE_EXTS,
      maxBytes: CONVERT_MAX_BYTES,
      timeoutMs: CONVERT_TIMEOUT_MS,
      features: CONVERT_FEATURES,
    };
  }

  _hasAccessGrant(grantor: string | null, grantee: string | null): boolean {
    return this.store.hasAccessGrant(grantor, grantee);
  }

  getFileById(fileId: string): FileInfo | null {
    return this.store.findFileById(fileId) || null;
  }

  async convert(
    userId: string | null,
    isAdminUser: boolean,
    fileId: string,
    unlockTokens: string[] = [],
    padService?: any
  ) {
    if (this.activeConverts >= CONVERT_MAX_CONCURRENT) {
      throw ServiceUnavailableError('Too many conversions in progress, try again shortly');
    }
    this.activeConverts++;
    let mdDiskPath: string | null = null;
    let lockAcquired = false;

    try {
      const file = this.store.findFileById(fileId);
      if (!file) throw NotFoundError('File not found');

      // Use shared auth helper for file access check (admins manage private pads too)
      const hasGrant = this._hasAccessGrant.bind(this);
      if (
        !isAdminUser &&
        !authCanAccessFile(userId, file, this.store.findPadById.bind(this.store), hasGrant)
      ) {
        throw ForbiddenError('Access denied');
      }

      if (file.originalName.toLowerCase().endsWith('.md')) {
        throw BadRequestError('Markdown files cannot be converted');
      }

      const pad = this.store.findPadById(file.padId);
      if (!pad) throw NotFoundError('Pad not found on disk');

      // Conversion REPLACES the source (removeFile + unlink below), so it enforces
      // the same destructive permission gate as deleteFile.
      if (!canModifyFile(userId, isAdminUser, file, pad)) {
        throw ForbiddenError('Access denied');
      }

      const filepath = resolveSafeFilePath(this.store.FILES_DIR, file.filename);
      let stat;
      try {
        stat = await fs.promises.stat(filepath);
      } catch {
        throw NotFoundError('File not found on disk');
      }
      if (stat.size > CONVERT_MAX_BYTES) {
        throw BadRequestError('File too large to convert');
      }

      // Prevent concurrent converts of the same file
      if (this.convertingFiles.has(fileId)) {
        throw ConflictError('Conversion already in progress');
      }
      this.convertingFiles.add(fileId);
      lockAcquired = true;

      const ext = path.extname(file.originalName).toLowerCase();
      let markdown;
      try {
        const buffer = await fs.promises.readFile(filepath);
        markdown = await this._convertInWorker(buffer, ext, file.mimeType, file.originalName);
      } catch (e: any) {
        if (e.message === 'CONVERT_TIMEOUT') {
          throw RequestTimeoutError('Conversion timed out');
        }
        if (e.message === 'UNSUPPORTED_FILE_TYPE' || e.code === 'UNSUPPORTED_FILE_TYPE') {
          throw new AppError('Unsupported file type', 415, 'UNSUPPORTED_FILE_TYPE');
        }
        if (e.code === 'CONVERSION_INPUT_ERROR') {
          throw new AppError('File could not be converted', 422, 'CONVERSION_INPUT_ERROR');
        }
        logger.error({ err: e }, 'Convert error');
        throw BadRequestError('Conversion failed');
      }

      // Re-validate source file & target pad after async worker (TOCTOU guard).
      const latestFile = this.store.findFileById(fileId);
      if (!latestFile) throw NotFoundError('File not found');
      const latestPad = this.store.findPadById(latestFile.padId);
      if (!latestPad) throw NotFoundError('Pad not found');

      const mdId = generateId();
      const mdDiskName = safeDiskName(mdId, latestFile.originalName, '.md');
      const safeMdName = mdDiskName.slice(mdId.length + 1);
      mdDiskPath = path.join(this.store.FILES_DIR, mdDiskName);

      // The converted markdown is a NEW row (≤50MB output cap) — instance and
      // per-owner quotas must apply here exactly as they do on upload, or
      // conversion becomes a quota bypass. Checked BEFORE the disk write so a
      // rejected conversion leaves neither an orphan md file nor a changed
      // source.
      const mdSize = Buffer.byteLength(markdown, 'utf8');
      const quotaOwner = resolveFileOwner(userId, latestPad);
      const releaseQuota = storageQuota.reserveChecked(this.store, mdSize, quotaOwner);
      try {
        try {
          await fs.promises.writeFile(mdDiskPath, markdown, 'utf8');

          // Re-verify state & lock synchronously after writing output to disk
          const confirmedFile = this.store.findFileById(fileId);
          if (!confirmedFile) throw NotFoundError('File not found');
          const confirmedPad = this.store.findPadById(confirmedFile.padId);
          if (!confirmedPad) throw NotFoundError('Pad not found');
          if (!canModifyFile(userId, isAdminUser, confirmedFile, confirmedPad)) {
            throw ForbiddenError('Access denied');
          }
          if (
            confirmedPad.password &&
            padService &&
            !hasValidUnlockToken(padService, unlockTokens, confirmedPad.id)
          ) {
            throw ForbiddenError('Pad locked');
          }

          const mdFile = {
            id: mdId,
            filename: mdDiskName,
            originalName: safeMdName,
            size: mdSize,
            mimeType: 'text/markdown',
            createdAt: Date.now(),
            ownerUserId: quotaOwner,
            padId: confirmedFile.padId,
          };

          this.store.createFile(mdFile);
          // The row accounts for its own bytes from here on, and releasing
          // before any await keeps the accounting exact.
          releaseQuota();
          this.store.removeFile(fileId);
          await safeUnlink(filepath);

          this.broadcast.toPad(file.padId, {
            type: 'file-deleted',
            padId: file.padId,
            fileId: file.id,
          });
          this.broadcast.toPad(
            mdFile.padId,
            {
              type: 'file-added',
              padId: mdFile.padId,
              file: mdFile,
            },
            null,
            mdFile.ownerUserId ? (ws) => Boolean(ws.userId) : undefined
          );

          return mdFile;
        } catch (err) {
          await safeUnlink(mdDiskPath);
          throw err;
        }
      } finally {
        // Idempotent: a no-op once the conversion committed above.
        releaseQuota();
      }
    } finally {
      if (lockAcquired) this.convertingFiles.delete(fileId);
      this.activeConverts--;
    }
  }

  _convertInWorker(
    buffer: Buffer,
    ext: string,
    mimeType: string,
    originalName: string
  ): Promise<string> {
    return new Promise((resolve, reject) => {
      // Transfer ownership of standalone ArrayBuffers (e.g. fs.readFile outputs
      // > 8KB) so large inputs aren't cloned a second time across threads.
      const canTransfer = buffer.byteOffset === 0 && buffer.byteLength === buffer.buffer.byteLength;
      const worker = new Worker(path.join(__dirname, '../../convert-worker.js'), {
        workerData: { buffer, ext, mimeType, originalName, maxBytes: CONVERT_MAX_BYTES },
        ...(canTransfer ? { transferList: [buffer.buffer] } : {}),
        resourceLimits: { maxOldGenerationSizeMb: CONVERT_WORKER_HEAP_MB },
      });
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | null = null;

      // `terminate()` stops the worker thread, but NOT any worker that thread
      // spawned: read-excel-file runs its XLSX parser in a nested worker
      // (worker-f) that this process holds no handle on, and Node gives us no
      // way to reach it (so no resourceLimits can be handed to it). So: await
      // the termination (the previous code fired and forgot, leaving the
      // outer thread's teardown unobserved), and bound the grandchild the
      // only way left — assertSafeArchive in convert-worker.js inflates every
      // entry through a capped streaming pipe BEFORE parsing (memory stays
      // bounded even when central-directory sizes lie) and concurrency is
      // capped.
      const stopWorker = async (why: string) => {
        if (timer) clearTimeout(timer);
        timer = null;
        try {
          await Promise.race([
            worker.terminate(),
            new Promise((r) => setTimeout(r, 2000).unref?.()),
          ]);
        } catch (err) {
          logger.warn({ err, why }, 'Failed to terminate convert worker');
        }
      };

      timer = setTimeout(() => {
        if (settled) return;
        settled = true;
        stopWorker('timeout').finally(() => reject(new Error('CONVERT_TIMEOUT')));
      }, CONVERT_TIMEOUT_MS);

      worker.on('message', (msg: any) => {
        if (settled) return;
        settled = true;
        void stopWorker('message');
        if (msg.ok) resolve(msg.markdown);
        else {
          const err = Object.assign(new Error(msg.error || 'Conversion failed'), {
            code: msg.code || 'CONVERSION_FAILED',
          });
          reject(err);
        }
      });
      worker.on('error', (err: Error) => {
        if (settled) return;
        settled = true;
        void stopWorker('error');
        logger.warn({ err }, 'Convert worker errored');
        reject(err);
      });
      worker.on('exit', (code: number) => {
        if (settled) return;
        settled = true;
        void stopWorker('exit');
        if (code !== 0) {
          reject(new Error(`Worker exited with code ${code}`));
        } else {
          reject(new Error('Conversion completed without producing output'));
        }
      });
    });
  }
}

export = ConvertService;
