'use strict';

import { s } from './schema';

const UpdateTextSchema = s.object({
  text: s.string().max(100000),
  _wsId: s.string().max(128).optional(),
  baseVersion: s.number().int().nonnegative().optional(),
});

const SetPasswordSchema = s.object({
  password: s.string().max(1024).nullable(),
  currentPassword: s.string().max(1024).optional(),
  _wsId: s.string().max(128).optional(),
});

const UnlockSchema = s.object({
  password: s.string().min(1).max(1024),
});

// Rollback is a full-body overwrite, so like the text-write path the base
// version is MANDATORY: without it there is no concurrency control at all.
const RevisionRestoreSchema = s.object({
  baseVersion: s.number().int().nonnegative(),
  _wsId: s.string().max(128).optional(),
});

export { UpdateTextSchema, SetPasswordSchema, UnlockSchema, RevisionRestoreSchema };

export const RenamePadSchema = s.object({ title: s.string().max(512).nullable() });
export const UpdatePadMetaSchema = s.object({
  title: s.string().max(512).nullable().optional(),
  folder: s.string().max(256).nullable().optional(),
  tags: s.stringArray().maxItems(20).itemMax(128).optional(),
  pinned: s.boolean().optional(),
});
