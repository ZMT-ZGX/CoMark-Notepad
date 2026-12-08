'use strict';

export interface TextOp {
  start: number;
  end: number;
  insert: string;
}

export interface RebaseResult {
  mergedText: string;
  serverPatchText: string;
}

/**
 * Convert a diff-match-patch diff list against `baseText` into contiguous
 * replacement spans in `baseText` coordinates.
 */
function diffToOps(diffs: Array<[number, string]>): TextOp[] {
  const ops: TextOp[] = [];
  let basePos = 0;
  let pending: TextOp | null = null;

  for (const [op, chunk] of diffs) {
    if (!chunk) continue;
    if (op === 0) {
      if (pending) {
        ops.push(pending);
        pending = null;
      }
      basePos += chunk.length;
    } else if (op === -1) {
      if (!pending) pending = { start: basePos, end: basePos + chunk.length, insert: '' };
      else pending.end += chunk.length;
      basePos += chunk.length;
    } else {
      if (!pending) pending = { start: basePos, end: basePos, insert: chunk };
      else pending.insert += chunk;
    }
  }
  if (pending) ops.push(pending);
  return ops;
}

/**
 * Transform a concurrent client edit onto the current server document when all
 * edited spans relative to `baseText` are strictly disjoint (at least one
 * untouched character between every server and client edit span).
 *
 * Overlapping or boundary-touching edits intentionally return `null` so callers
 * fall back to conflict rejection (`patch-nack`).
 */
export function rebaseDisjoint(
  dmp: any,
  baseText: string,
  serverText: string,
  clientText: string
): RebaseResult | null {
  if (baseText === serverText || baseText === clientText) return null;

  const serverOps = diffToOps(dmp.diff_main(baseText, serverText));
  const clientOps = diffToOps(dmp.diff_main(baseText, clientText));
  if (serverOps.length === 0 || clientOps.length === 0) return null;

  for (const sOp of serverOps) {
    for (const cOp of clientOps) {
      const strictlySeparated = sOp.end + 1 <= cOp.start || cOp.end + 1 <= sOp.start;
      if (!strictlySeparated) return null;
    }
  }

  const allOps = [...serverOps, ...clientOps].sort((a, b) => a.start - b.start || a.end - b.end);

  let cursor = 0;
  let mergedText = '';
  for (const op of allOps) {
    if (op.start < cursor || op.end > baseText.length) return null;
    mergedText += baseText.slice(cursor, op.start) + op.insert;
    cursor = op.end;
  }
  mergedText += baseText.slice(cursor);

  const serverPatches = dmp.patch_make(serverText, mergedText);
  const serverPatchText = dmp.patch_toText(serverPatches);
  if (!serverPatchText || mergedText === serverText) return null;

  return { mergedText, serverPatchText };
}
