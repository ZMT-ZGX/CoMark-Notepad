'use strict';

import { s } from './schema';

const RegisterSchema = s.object({
  expiresInDays: s.number().int().min(1).optional(),
  displayName: s.string().trim().max(64).optional(),
});

const VerifySchema = s.object({
  token: s.string().min(1).max(512),
});

const UpdateProfileSchema = s.object({
  // null / "" clears the name back to the anonymous user code.
  displayName: s.string().trim().max(64).nullable().optional(),
});

export { RegisterSchema, VerifySchema, UpdateProfileSchema };
