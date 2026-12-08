'use strict';

import type { CoMarkWebSocket } from '../types';
const express = require('express');
const {
  checkOrigin,
  createRateLimiter,
  requirePadUnlock,
  extractPadTokens,
} = require('../middlewares/security');
const { isAdmin } = require('../middlewares/auth');
const { requireWriteAccess } = require('../middlewares/writeAccess');
const { closePadClients } = require('../ws/close');
const { validate, parsePositiveIntId } = require('../middlewares/validate');
const {
  UpdateTextSchema,
  SetPasswordSchema,
  UnlockSchema,
  RevisionRestoreSchema,
  UpdatePadMetaSchema,
} = require('../validators/pads');

const writeLimiter = createRateLimiter(60 * 1000, 60, 'Too many write requests.');
const unlockLimiter = createRateLimiter(
  15 * 60 * 1000,
  20,
  'Too many unlock attempts. Please try again later.'
);
const publicPadCreateLimiter = createRateLimiter(
  15 * 60 * 1000,
  5,
  'Too many public pad creations.',
  { skip: (req: any) => !!req.userId }
);

function createRouter(
  padService: any,
  getPadClients: (padId: number) => Set<CoMarkWebSocket> | undefined,
  writeAccessService: any
) {
  const router = express.Router();
  const padUnlock = requirePadUnlock(padService);
  const writeGate = requireWriteAccess(writeAccessService);

  // Get pad content
  router.get('/:id', padUnlock, async (req: any, res: any, next: any) => {
    try {
      const padId = parsePositiveIntId(req.params.id);
      const pad = await padService.getPad(req.userId, padId);
      res.json({
        id: pad.id,
        text: pad.text,
        textVersion: pad.textVersion,
        hasPassword: !!pad.password,
      });
    } catch (e) {
      next(e);
    }
  });

  // Update pad text (PUT for normal sync; POST alias for navigator.sendBeacon)
  const updatePadText = async (req: any, res: any, next: any) => {
    try {
      const padId = parsePositiveIntId(req.params.id);
      const { text, _wsId, baseVersion } = req.body;
      const updated = await padService.updateText(
        req.userId,
        padId,
        text,
        _wsId,
        baseVersion ?? null
      );
      if (updated && updated.conflict) {
        return res
          .status(409)
          .json({ conflict: true, text: updated.pad.text, textVersion: updated.pad.textVersion });
      }
      res.json({ ok: true, textVersion: updated.textVersion });
    } catch (e) {
      next(e);
    }
  };

  router.put(
    '/:id/text',
    writeLimiter,
    checkOrigin,
    writeGate,
    padUnlock,
    validate(UpdateTextSchema),
    updatePadText
  );
  router.post(
    '/:id/text',
    writeLimiter,
    checkOrigin,
    writeGate,
    padUnlock,
    validate(UpdateTextSchema),
    updatePadText
  );

  // Create new pad
  router.post(
    '/',
    publicPadCreateLimiter,
    checkOrigin,
    writeGate,
    async (req: any, res: any, next: any) => {
      try {
        const pad = await padService.createPad(req.userId);
        res.json({
          id: pad.id,
          text: '',
          textVersion: 0,
          hasPassword: false,
          ownerUserId: pad.ownerUserId,
        });
      } catch (e) {
        next(e);
      }
    }
  );

  router.patch(
    '/:id',
    writeLimiter,
    checkOrigin,
    writeGate,
    padUnlock,
    validate(UpdatePadMetaSchema),
    async (req: any, res: any, next: any) => {
      try {
        const padId = parsePositiveIntId(req.params.id);
        res.json(await padService.updatePadMeta(req.userId, isAdmin(req), padId, req.body));
      } catch (e) {
        next(e);
      }
    }
  );

  // Set/change/remove pad password
  router.post(
    '/:id/password',
    unlockLimiter,
    checkOrigin,
    writeGate,
    validate(SetPasswordSchema),
    async (req: any, res: any, next: any) => {
      try {
        const padId = parsePositiveIntId(req.params.id);
        // Match any of the comma-separated unlock tokens for THIS pad.
        const tokens = extractPadTokens(req);
        const unlockToken =
          tokens.find((t: string) => padService.isValidUnlockToken(t, padId)) || tokens[0] || null;
        const { password, currentPassword, _wsId } = req.body;
        const result = await padService.setPassword(
          req.userId,
          isAdmin(req),
          padId,
          password,
          currentPassword,
          unlockToken,
          _wsId
        );
        res.json(result);
      } catch (e) {
        next(e);
      }
    }
  );

  // Delete pad (owner/admin can delete even without unlock token)
  router.delete('/:id', checkOrigin, writeGate, async (req: any, res: any, next: any) => {
    try {
      const padId = parsePositiveIntId(req.params.id);

      const result = await padService.deletePad(req.userId, isAdmin(req), padId);

      // Disconnect AFTER successful deletion
      closePadClients(getPadClients, padId, 4404, 'Pad deleted');

      res.json(result);
    } catch (e) {
      next(e);
    }
  });

  // Unlock pad (verify password)
  router.post(
    '/:id/unlock',
    unlockLimiter,
    checkOrigin,
    validate(UnlockSchema),
    async (req: any, res: any, next: any) => {
      try {
        const padId = parsePositiveIntId(req.params.id);
        await padService.getPad(req.userId, padId); // access check
        const result = await padService.unlockPad(req.userId || null, padId, req.body.password);
        res.json(result);
      } catch (e) {
        next(e);
      }
    }
  );

  // ── Revision history (revision-history-and-trash.md §5.5) ──────────
  // Manage-level authorization (canManagePad) lives in the service; the lock
  // gate is enforced here via padUnlock like every other pad-scoped route.

  // Revision metadata list — never includes bodies.
  router.get('/:id/revisions', padUnlock, async (req: any, res: any, next: any) => {
    try {
      const padId = parsePositiveIntId(req.params.id);
      const revisions = await padService.listRevisions(req.userId, isAdmin(req), padId);
      res.json(revisions);
    } catch (e) {
      next(e);
    }
  });

  // Single snapshot preview — full body of one revision (read-only).
  router.get('/:id/revisions/:rid', padUnlock, async (req: any, res: any, next: any) => {
    try {
      const padId = parsePositiveIntId(req.params.id);
      const revisionId = parsePositiveIntId(req.params.rid, 'revision ID');
      const revision = await padService.getRevision(req.userId, isAdmin(req), padId, revisionId);
      res.json(revision);
    } catch (e) {
      next(e);
    }
  });

  // Roll back to a revision (write path #12: gated mode requires a grant).
  router.post(
    '/:id/revisions/:rid/restore',
    writeLimiter,
    checkOrigin,
    writeGate,
    padUnlock,
    validate(RevisionRestoreSchema),
    async (req: any, res: any, next: any) => {
      try {
        const padId = parsePositiveIntId(req.params.id);
        const revisionId = parsePositiveIntId(req.params.rid, 'revision ID');
        const { baseVersion, _wsId } = req.body;
        const result = await padService.restoreRevision(
          req.userId,
          isAdmin(req),
          padId,
          revisionId,
          baseVersion,
          _wsId || null
        );
        if (result && result.conflict) {
          return res.status(409).json({
            conflict: true,
            error: 'Version conflict',
            text: result.pad.text,
            textVersion: result.pad.textVersion,
          });
        }
        res.json(result);
      } catch (e) {
        next(e);
      }
    }
  );

  return router;
}

module.exports = createRouter;
