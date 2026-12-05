'use strict';

import { z } from 'zod';

const UpdateTextSchema = z.object({
  text: z.string().max(100000),
  _wsId: z.string().optional(),
  baseVersion: z.number().int().nonnegative().optional(),
});

const SetPasswordSchema = z.object({
  password: z.string().max(1024).nullable(),
  currentPassword: z.string().max(1024).optional(),
  _wsId: z.string().optional(),
});

const UnlockSchema = z.object({
  password: z.string().min(1).max(1024),
});

// Rollback is a full-body overwrite, so like the text-write path the base
// version is MANDATORY: without it there is no concurrency control at all.
const RevisionRestoreSchema = z.object({
  baseVersion: z.number().int().nonnegative(),
  _wsId: z.string().optional(),
});

export type UpdateTextInput = z.infer<typeof UpdateTextSchema>;
export type SetPasswordInput = z.infer<typeof SetPasswordSchema>;
export type UnlockInput = z.infer<typeof UnlockSchema>;
export type RevisionRestoreInput = z.infer<typeof RevisionRestoreSchema>;

export { UpdateTextSchema, SetPasswordSchema, UnlockSchema, RevisionRestoreSchema };

export const RenamePadSchema = z.object({ title: z.string().nullable() });
