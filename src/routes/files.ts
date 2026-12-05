'use strict';

const express = require('express');
const rateLimit = require('express-rate-limit');
const { checkOrigin, requirePadUnlock, extractPadTokens } = require('../middlewares/security');
const { isAdmin } = require('../middlewares/auth');
const { contentDisposition } = require('../utils/file');
const { UnauthorizedError } = require('../utils/errors');
const { validate } = require('../middlewares/validate');
const { ClearFilesSchema, DeleteFileSchema } = require('../validators/files');
const { requireWriteAccess } = require('../middlewares/writeAccess');

const clearFilesLimiter = rateLimit({
  windowMs: 15 * 60 * 1000,
  max: 5,
  standardHeaders: true,
  legacyHeaders: false,
  message: { error: 'Too many clear-all attempts.' },
});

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
      res.setHeader('Content-Disposition', contentDisposition('attachment', file.originalName));
      const rawMime = file.mimeType || 'application/octet-stream';
      const safeMime = /(javascript|ecmascript|html|svg|xml)/i.test(rawMime)
        ? 'application/octet-stream'
        : rawMime;
      res.type(safeMime);
      res.sendFile(filepath, { dotfiles: 'allow' }, (err: any) => {
        if (err && err.code === 'ENOENT') {
          if (!res.headersSent) res.status(404).json({ error: 'File not found on disk' });
          return;
        }
        if (err && !res.headersSent) {
          res.status(500).json({ error: 'Download failed' });
        }
      });
    } catch (e) {
      next(e);
    }
  });

  // Delete single file
  router.delete(
    '/:id',
    checkOrigin,
    writeGate,
    filePadUnlock,
    validate(DeleteFileSchema),
    async (req: any, res: any, next: any) => {
      try {
        const excludeWsId = req.body._wsId;

        // Anonymous deletion of any file: prompt login (401) rather than
        // letting it fall through to a confusing "Access denied" (403).
        const file = fileService.getFileById(req.params.id);
        if (file && !req.userId && !isAdmin(req)) {
          throw UnauthorizedError('Authentication required');
        }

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
    clearPadUnlock,
    validate(ClearFilesSchema),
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
