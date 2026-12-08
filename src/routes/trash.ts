'use strict';

/**
 * Trash endpoints (revision-history-and-trash.md §5.5).
 *
 * Soft-deleted pads live here until restore or purge. Restore and purge are
 * destructive write paths — both sit behind requireWriteAccess like every
 * other write (the gated-mode coverage list in tests/write-access.test.js
 * counts them).
 */

import type { CoMarkWebSocket } from '../types';
const express = require('express');
const { checkOrigin, createRateLimiter } = require('../middlewares/security');
const { requireWriteAccess } = require('../middlewares/writeAccess');
const { closePadClients } = require('../ws/close');
const { parsePositiveIntId } = require('../middlewares/validate');
const { isAdmin } = require('../middlewares/auth');

const writeLimiter = createRateLimiter(60 * 1000, 60, 'Too many write requests.');

function createTrashRouter(
  padService: any,
  getPadClients: (padId: number) => Set<CoMarkWebSocket> | undefined,
  writeAccessService: any
) {
  const router = express.Router();
  const writeGate = requireWriteAccess(writeAccessService);

  // Trash list — pads the caller is allowed to manage.
  router.get('/', async (req: any, res: any, next: any) => {
    try {
      res.json(await padService.listTrash(req.userId, isAdmin(req)));
    } catch (e) {
      next(e);
    }
  });

  // Restore from trash (write path #13).
  router.post(
    '/:id/restore',
    writeLimiter,
    checkOrigin,
    writeGate,
    async (req: any, res: any, next: any) => {
      try {
        const padId = parsePositiveIntId(req.params.id);
        const result = await padService.restoreTrashPad(req.userId, isAdmin(req), padId);
        res.json(result);
      } catch (e) {
        next(e);
      }
    }
  );

  // Permanent delete (write path #14). Any sockets still parked on the pad
  // (e.g. a client that never processed the earlier 4404) are closed first.
  router.delete('/:id', checkOrigin, writeGate, async (req: any, res: any, next: any) => {
    try {
      const padId = parsePositiveIntId(req.params.id);
      const result = await padService.purgeTrashPad(req.userId, isAdmin(req), padId);
      closePadClients(getPadClients, padId, 4404, 'Pad deleted');
      res.json(result);
    } catch (e) {
      next(e);
    }
  });

  return router;
}

module.exports = createTrashRouter;
