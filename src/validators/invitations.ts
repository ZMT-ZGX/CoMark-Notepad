'use strict';

import { s } from './schema';

const CreateInvitationSchema = s.object({
  maxUses: s.number().int().min(0).max(10000).default(1),
  expiresInHours: s.number().positive().max(87600).optional(),
});

const RedeemInvitationSchema = s.object({
  token: s.string().min(1).max(512),
});

export { CreateInvitationSchema, RedeemInvitationSchema };
