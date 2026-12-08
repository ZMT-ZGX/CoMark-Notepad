'use strict';

import { s } from './schema';

const ClearFilesSchema = s.object({
  padId: s.number().int().positive(),
  _wsId: s.string().max(128).optional(),
});

const DeleteFileSchema = s.object({
  _wsId: s.string().max(128).optional(),
});

export { ClearFilesSchema, DeleteFileSchema };
