'use strict';

import type { DataStore, CoMarkWebSocket } from '../types';
const {
  NotFoundError,
  ForbiddenError,
  BadRequestError,
  ConflictError,
  GoneError,
} = require('../utils/errors');
const { generateInviteToken } = require('../utils/crypto');
const { safeClose } = require('../ws/close');

class InviteService {
  store: DataStore;
  getPadClients: ((padId: number) => Set<CoMarkWebSocket> | undefined) | null;

  constructor(
    store: DataStore,
    getPadClients: ((padId: number) => Set<CoMarkWebSocket> | undefined) | null = null
  ) {
    this.store = store;
    this.getPadClients = getPadClients;
  }

  async create(userId: string | null, maxUses: number, expiresInHours: number) {
    const token = generateInviteToken();
    const invite = {
      token,
      creatorCode: userId,
      maxUses: maxUses > 0 ? maxUses : 0, // 0 = unlimited
      useCount: 0,
      expiresAt: expiresInHours > 0 ? Date.now() + expiresInHours * 3600000 : null,
      createdAt: Date.now(),
    };
    this.store.createInvitation(invite);
    return { token, maxUses, expiresInHours: expiresInHours || null };
  }

  async redeem(userId: string | null, token: string) {
    const invite = this.store.findInvitationByToken(token);
    if (!invite) throw NotFoundError('Invalid invitation token');
    if (invite.expiresAt && Date.now() > invite.expiresAt) {
      throw GoneError('Invitation expired');
    }
    if (invite.maxUses > 0 && invite.useCount >= invite.maxUses) {
      throw GoneError('Invitation fully redeemed');
    }
    if (invite.creatorCode === userId) {
      throw BadRequestError('Cannot redeem your own invitation');
    }
    if (this.store.hasAccessGrant(invite.creatorCode, userId)) {
      throw ConflictError('Already have access from this inviter');
    }

    try {
      this.store.addAccessGrant({
        inviteToken: token,
        grantorCode: invite.creatorCode,
        granteeCode: userId,
        grantedAt: Date.now(),
      });
    } catch (e) {
      // addGrant throws INVITE_LIMIT_REACHED if the atomic increment hit the
      // max_uses cap; surface it as a clean "fully redeemed" error.
      if ((e as Error).message === 'INVITE_LIMIT_REACHED') {
        throw GoneError('Invitation fully redeemed');
      }
      if ((e as Error).message === 'GRANT_ALREADY_EXISTS') {
        throw ConflictError('Already have access from this inviter');
      }
      throw e;
    }
    return { ok: true, grantorCode: invite.creatorCode };
  }

  async list(userId: string | null) {
    return {
      created: this.store.listInvitationsByCreator(userId),
      received: this.store.listGrantsByGrantee(userId),
    };
  }

  async delete(userId: string | null, token: string) {
    const invite = this.store.findInvitationByToken(token);
    if (!invite) throw NotFoundError('Token not found');
    if (invite.creatorCode !== userId) throw ForbiddenError('Not your invitation');
    const result = this.store.removeInvitation(token);
    if (result) this.closeRevokedClients(userId);
    return result;
  }

  closeRevokedClients(ownerUserId: string | null) {
    const pads = this.store.findAllPadMeta().filter((pad) => pad.ownerUserId === ownerUserId);
    for (const pad of pads) {
      const clients = this.getPadClients ? this.getPadClients(pad.id) : undefined;
      if (!clients) continue;
      for (const ws of Array.from(clients) as CoMarkWebSocket[]) {
        if (ws.userId === ownerUserId) continue;
        if (ws.userId && this.store.hasAccessGrant(ownerUserId, ws.userId)) continue;
        // Every close goes through safeClose (AGENTS.md): `ws` throws a
        // synchronous RangeError on a reason over 123 bytes, and a throw from
        // inside a service method has no net below it.
        safeClose(ws, 4401, 'Access revoked');
      }
    }
  }
}

export = InviteService;
