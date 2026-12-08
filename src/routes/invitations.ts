'use strict';

const express = require('express');
const { ipKeyGenerator } = require('express-rate-limit');
const { checkOrigin, createRateLimiter } = require('../middlewares/security');
const { UnauthorizedError } = require('../utils/errors');
const { validate } = require('../middlewares/validate');
const { CreateInvitationSchema, RedeemInvitationSchema } = require('../validators/invitations');
const { requireWriteAccess } = require('../middlewares/writeAccess');

const redeemLimiter = createRateLimiter(15 * 60 * 1000, 20, 'Too many redeem attempts.');

const inviteCreateLimiter = createRateLimiter(15 * 60 * 1000, 20, 'Too many invitations created.', {
  keyGenerator: (req: any) =>
    req.userId || ipKeyGenerator(req.ip || req.socket.remoteAddress || ''),
});

function createRouter(inviteService: any, writeAccessService: any) {
  const router = express.Router();
  const writeGate = requireWriteAccess(writeAccessService);

  // Create invitation
  router.post(
    '/',
    inviteCreateLimiter,
    checkOrigin,
    writeGate,
    validate(CreateInvitationSchema),
    async (req: any, res: any, next: any) => {
      try {
        if (!req.userId) throw UnauthorizedError('Authentication required');
        const { maxUses, expiresInHours = 0 } = req.body;

        const result = await inviteService.create(req.userId, maxUses, expiresInHours);
        res.json(result);
      } catch (e) {
        next(e);
      }
    }
  );

  // Redeem invitation — NOT behind writeGate so that gated-mode users
  // without a write_grant can still redeem invitations to obtain access.
  router.post(
    '/redeem',
    redeemLimiter,
    checkOrigin,
    validate(RedeemInvitationSchema),
    async (req: any, res: any, next: any) => {
      try {
        if (!req.userId) throw UnauthorizedError('Authentication required');
        const { token } = req.body;

        const result = await inviteService.redeem(req.userId, token);
        res.json(result);
      } catch (e) {
        next(e);
      }
    }
  );

  // List invitations
  router.get('/', async (req: any, res: any, next: any) => {
    try {
      if (!req.userId) throw UnauthorizedError('Authentication required');
      const result = await inviteService.list(req.userId);
      res.json(result);
    } catch (e) {
      next(e);
    }
  });

  // Delete invitation — NOT behind writeGate so users whose grant expired or
  // was revoked can still revoke their own outstanding invitations.
  router.delete('/:token', checkOrigin, async (req: any, res: any, next: any) => {
    try {
      if (!req.userId) throw UnauthorizedError('Authentication required');
      const result = await inviteService.delete(req.userId, req.params.token);
      res.json(result);
    } catch (e) {
      next(e);
    }
  });

  return router;
}

module.exports = createRouter;
