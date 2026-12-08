'use strict';

const { BadRequestError } = require('./errors');

/**
 * Pad titles (docs/batch-2026-12-titles-images-drill.md §2).
 *
 * A pad's effective title is its explicit title when it has one, and otherwise
 * a label derived from the first meaningful line of the body. Deriving gives
 * an unnamed pad a recognisable tab label with zero effort from the user — the
 * way Memos titles a note by its first line. The explicit title is what the
 * user chose and always wins.
 *
 * The browser mirrors `derivePadTitle` so the tab of the pad being edited can
 * follow its first line live; keep the two in step.
 */

// Longest derived title, in unicode code points.
const DERIVED_TITLE_MAX = 30;
// Only the start of the body is inspected — a title lives on the first line,
// and this keeps the derivation O(1) on the per-keystroke write path.
const DERIVED_TITLE_HEAD = 400;
// Longest explicit title, in unicode code points.
const TITLE_MAX = 80;

/**
 * Derive a title from the first non-blank line of a pad body, with the
 * Markdown that only decorates that line removed (headings, blockquotes, list
 * markers, emphasis, link syntax). A line that is nothing but an image is
 * content, not a name, and is skipped. Null for an empty or image-only body.
 */
function derivePadTitle(text: string): string | null {
  if (!text) return null;
  const head = text.length > DERIVED_TITLE_HEAD ? text.slice(0, DERIVED_TITLE_HEAD) : text;
  for (const rawLine of head.split('\n')) {
    if (/^\s*!\[[^\]]*\]\([^)]*\)\s*$/.test(rawLine)) continue;
    let line = rawLine.replace(/\*\*|__|`/g, '');
    // `#` and `>` are never part of a word; a list marker only counts when a
    // space follows it, so "-10 度" keeps its minus sign.
    line = line.replace(/^[\s>#]+/, '');
    line = line.replace(/^(?:[-*+]|\d+[.)])\s+/, '');
    // [text](url) → text, but never ![alt](url)
    line = line.replace(/(?<!!)\[([^\]]+)\]\([^)]*\)/g, '$1');
    line = line
      .replace(/\s+/g, ' ')
      .replace(/^[\s*~_]+|[\s*~_]+$/g, '')
      .trim();
    if (!line) continue;
    const chars = Array.from(line);
    return chars.length > DERIVED_TITLE_MAX
      ? `${chars.slice(0, DERIVED_TITLE_MAX).join('')}…`
      : line;
  }
  return null;
}

/**
 * Normalise a user-supplied title: one line, single spaces, trimmed. Returns
 * null for a title that is empty after normalisation — "no explicit title",
 * which hands the pad back to the derived one.
 */
function normalizePadTitle(raw: string): string | null {
  // Fast guard against multi-MB payloads before regex / code-point iteration.
  if (raw.length > 512) {
    throw BadRequestError('Title too long');
  }
  return (
    raw
      .replace(/[\u0000-\u001f\u007f]/g, ' ')
      .replace(/\s+/g, ' ')
      .trim() || null
  );
}

/** Length in unicode code points, which is what the title limits count. */
function titleLength(title: string): number {
  return Array.from(title).length;
}

const FOLDER_MAX = 40;
const TAG_MAX = 20;
const TAGS_MAX_COUNT = 8;

function cleanSingleLineText(raw: string, maxInputLen: number, label: string): string {
  if (raw.length > maxInputLen) {
    throw BadRequestError(`${label} too long`);
  }
  return raw
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
}

/** 规范化文件夹名：空串转为 null，超长抛出 400。 */
function normalizeFolder(raw: string | null): string | null {
  if (raw == null) return null;
  const clean = cleanSingleLineText(raw, 256, 'Folder');
  if (!clean) return null;
  if (titleLength(clean) > FOLDER_MAX) {
    throw BadRequestError(`Folder is too long (max ${FOLDER_MAX} characters)`);
  }
  return clean;
}

/** 规范化标签列表：去掉前导 #、按大小写去重，限制个数与单标签长度。 */
function normalizeTags(raw: string[]): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  for (const entry of raw) {
    const clean = cleanSingleLineText(entry, 128, 'Tag').replace(/^#+/, '').trim();
    if (!clean) continue;
    if (titleLength(clean) > TAG_MAX) {
      throw BadRequestError(`Tag is too long (max ${TAG_MAX} characters)`);
    }
    const key = clean.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(clean);
    if (out.length > TAGS_MAX_COUNT) {
      throw BadRequestError(`Too many tags (max ${TAGS_MAX_COUNT})`);
    }
  }
  return out;
}

module.exports = {
  TITLE_MAX,
  FOLDER_MAX,
  TAG_MAX,
  TAGS_MAX_COUNT,
  derivePadTitle,
  normalizePadTitle,
  normalizeFolder,
  normalizeTags,
  titleLength,
};
