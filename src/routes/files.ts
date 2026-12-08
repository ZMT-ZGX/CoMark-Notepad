'use strict';

const express = require('express');
const {
  checkOrigin,
  createRateLimiter,
  requirePadUnlock,
  extractPadTokens,
} = require('../middlewares/security');
const { isAdmin } = require('../middlewares/auth');
const { contentDisposition } = require('../utils/file');
const { UnauthorizedError } = require('../utils/errors');
const { validate } = require('../middlewares/validate');
const { ClearFilesSchema, DeleteFileSchema } = require('../validators/files');
const { requireWriteAccess } = require('../middlewares/writeAccess');

const clearFilesLimiter = createRateLimiter(15 * 60 * 1000, 5, 'Too many clear-all attempts.');

const ALLOWED_DOWNLOAD_MIMES = new Set([
  'image/png',
  'image/jpeg',
  'image/gif',
  'image/webp',
  'image/avif',
  'text/plain',
  'text/markdown',
  'text/csv',
  'application/pdf',
]);

function createRouter(fileService: any, padService: any, writeAccessService: any) {
  const router = express.Router();
  const writeGate = requireWriteAccess(writeAccessService);
  const filePadUnlock = requirePadUnlock(padService, (req: any) => {
    const f = fileService.getFileById(req.params.id);
    return f ? f.padId : NaN;
  });

  // Download file
  router.get('/:id', async (req: any, res: any, next: any) => {
    try {
      // Header only — query padToken would land in access / proxy logs.
      // Pass all tokens so the correct pad's unlock is matched (not just [0]).
      const unlockTokens = extractPadTokens(req);
      const { file, filepath } = await fileService.downloadFile(
        req.userId,
        req.params.id,
        unlockTokens
      );

      res.setHeader('X-Content-Type-Options', 'nosniff');
      res.setHeader('Content-Security-Policy', 'sandbox');
      res.setHeader('Cache-Control', 'private, no-store');
      res.setHeader('Content-Disposition', contentDisposition('attachment', file.originalName));
      const baseMime = (file.mimeType || '').split(';')[0].trim().toLowerCase();
      const safeMime = ALLOWED_DOWNLOAD_MIMES.has(baseMime) ? baseMime : 'application/octet-stream';
      res.setHeader('Content-Type', safeMime);
      res.sendFile(filepath, { dotfiles: 'allow', cacheControl: false }, (err: any) => {
        if (err && !res.headersSent) {
          res.removeHeader('Content-Disposition');
          res.removeHeader('Content-Security-Policy');
          res.removeHeader('Content-Type');
          if (err.code === 'ENOENT') {
            res.status(404).json({ error: 'File not found on disk' });
          } else {
            res.status(500).json({ error: 'Download failed' });
          }
        }
      });
    } catch (e) {
      next(e);
    }
  });

  const requireDeleteAuth = (req: any, _res: any, next: any) => {
    if (!req.userId && !isAdmin(req)) return next(UnauthorizedError('Authentication required'));
    next();
  };

  // Delete single file
  router.delete(
    '/:id',
    checkOrigin,
    writeGate,
    requireDeleteAuth,
    filePadUnlock,
    validate(DeleteFileSchema),
    async (req: any, res: any, next: any) => {
      try {
        const excludeWsId = req.body._wsId;
        const result = await fileService.deleteFile(
          req.userId,
          isAdmin(req),
          req.params.id,
          excludeWsId
        );
        res.json(result);
      } catch (e) {
        next(e);
      }
    }
  );

  // Clear all files (scoped to current pad)
  const clearPadUnlock = requirePadUnlock(padService, (req: any) => Number(req.body?.padId));
  router.delete(
    '/',
    clearFilesLimiter,
    checkOrigin,
    writeGate,
    validate(ClearFilesSchema),
    clearPadUnlock,
    async (req: any, res: any, next: any) => {
      try {
        const { padId: targetPadId, _wsId: excludeWsId } = req.body;
        const result = await fileService.clearFiles(
          req.userId,
          isAdmin(req),
          targetPadId,
          excludeWsId
        );
        res.json(result);
      } catch (e) {
        next(e);
      }
    }
  );

  return router;
}

module.exports = createRouter;
