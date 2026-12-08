'use strict';

const { parentPort, workerData } = require('worker_threads');
const zlib = require('zlib');

// Lazy-load heavy format libraries inside the handler that needs them so
// lightweight conversions (TXT/CSV/JSON/XML/YAML/images) skip loading ~26 MB
// of PDF/Office/HTML parsers on every worker spawn.
let _mammoth;
let _PDFParse;
let _TurndownService;
let _gfm;
let _readExcelFile;
let _AdmZip;

function getMammoth() {
  return (_mammoth ||= require('mammoth'));
}
function getPdfParse() {
  return (_PDFParse ||= require('pdf-parse').PDFParse);
}
function getTurndown() {
  if (!_TurndownService) {
    _TurndownService = require('turndown');
    _gfm = require('@joplin/turndown-plugin-gfm').gfm;
  }
  return { TurndownService: _TurndownService, gfm: _gfm };
}
function getReadExcelFile() {
  return (_readExcelFile ||= require('read-excel-file/node'));
}
function getAdmZip() {
  return (_AdmZip ||= require('adm-zip'));
}

// CONVERT_MAX_BYTES, passed in by convertService so the archive caps move
// with the configured upload/convert ceiling instead of a hardcoded constant.
const CONFIGURED_MAX_BYTES =
  Number(workerData && workerData.maxBytes) > 0 ? Number(workerData.maxBytes) : 104857600;

const MAX_OUTPUT_BYTES = 50 * 1024 * 1024; // 50 MB
const TEXT_DECODER = new TextDecoder('utf-8', { fatal: false });

function conversionInputError(message) {
  const err = new Error(message);
  err.code = 'CONVERSION_INPUT_ERROR';
  return err;
}

function decodeText(buffer) {
  // Buffer is a Uint8Array — decode() reads it in place. Buffer.from would
  // copy the whole body for nothing.
  return TEXT_DECODER.decode(buffer);
}

// ── MIME / content sniffing ─────────────────────────────────────────────────

/**
 * Detect file type from magic bytes, then fall back to extension.
 * Returns { ext: '.pdf', mime: 'application/pdf' }
 */
function detectFileType(buffer, originalName, mimeType) {
  // Zero-copy discipline for this worker: `buffer` is the structured-clone
  // copy handed to us via workerData and is treated as read-only everywhere,
  // so every consumer below takes it by reference. Buffer.from(buffer) here
  // (and at the mammoth/adm-zip/read-excel-file call sites) would put a second
  // full copy of a possibly-100MB input on the heap and blow the worker's
  // resourceLimits.
  const buf = buffer;
  const ext = (originalName && originalName.match(/\.([^.]+)$/) || [])[1] || '';
  const extL = ext.toLowerCase();

  // Magic-byte detection
  if (buf.length >= 5 && buf[0] === 0x25 && buf[1] === 0x50 && buf[2] === 0x44 && buf[3] === 0x46 && buf[4] === 0x2D) {
    return { ext: '.pdf', mime: 'application/pdf' };
  }
  // ZIP container — inspect internal structure
  if (buf.length >= 4 && buf[0] === 0x50 && buf[1] === 0x4B && (buf[2] === 0x03 || buf[2] === 0x05 || buf[2] === 0x07)) {
    return detectZipType(buf, extL);
  }
  if (buf.length >= 3 && buf[0] === 0xFF && buf[1] === 0xD8 && buf[2] === 0xFF) {
    return { ext: '.jpg', mime: 'image/jpeg' };
  }
  if (buf.length >= 8 &&
      buf[0] === 0x89 && buf[1] === 0x50 && buf[2] === 0x4E && buf[3] === 0x47 &&
      buf[4] === 0x0D && buf[5] === 0x0A && buf[6] === 0x1A && buf[7] === 0x0A) {
    return { ext: '.png', mime: 'image/png' };
  }
  if (buf.length >= 6 &&
      (buf.toString('ascii', 0, 6) === 'GIF87a' || buf.toString('ascii', 0, 6) === 'GIF89a')) {
    return { ext: '.gif', mime: 'image/gif' };
  }

  // Fall back to extension (normalise aliases)
  const extMap = {
    txt: '.txt', text: '.txt', log: '.log',
    csv: '.csv', html: '.html', htm: '.html',
    json: '.json', xml: '.xml', yaml: '.yaml', yml: '.yml',
    pdf: '.pdf', docx: '.docx', xlsx: '.xlsx', pptx: '.pptx',
    jpg: '.jpg', jpeg: '.jpg', png: '.png', gif: '.gif',
  };
  const mapped = extMap[extL];
  if (mapped) return { ext: mapped, mime: mimeType || `application/octet-stream` };

  return { ext: `.${extL}`, mime: mimeType || 'application/octet-stream' };
}

const MAX_ARCHIVE_ENTRIES = 5000;
const MAX_ENTRY_COMPRESSION_RATIO = 200;
const MAX_ENTRY_UNCOMPRESSED_BYTES = CONFIGURED_MAX_BYTES;
const MAX_TOTAL_UNCOMPRESSED_BYTES = CONFIGURED_MAX_BYTES;
const MAX_TABLE_COLS = 1000;
const MAX_TABLE_ROWS = 100000;
const MAX_TABLE_CELLS = 2000000;

function detectZipType(buf, fallbackExt) {
  try {
    const AdmZip = getAdmZip();
    const zip = new AdmZip(buf);
    if (zip.getEntryCount() > MAX_ARCHIVE_ENTRIES) {
      if (['docx', 'xlsx', 'pptx'].includes(fallbackExt)) {
        return { ext: `.${fallbackExt}`, mime: 'application/octet-stream' };
      }
      return { ext: '.zip', mime: 'application/zip' };
    }
    const entries = new Set(zip.getEntries().map(e => e.entryName));
    if (entries.has('word/document.xml'))  return { ext: '.docx', mime: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document' };
    if (entries.has('xl/workbook.xml'))     return { ext: '.xlsx', mime: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet' };
    if (entries.has('ppt/presentation.xml')) return { ext: '.pptx', mime: 'application/vnd.openxmlformats-officedocument.presentationml.presentation' };
    // Unknown ZIP — fall back to extension hint
    if (['docx', 'xlsx', 'pptx'].includes(fallbackExt)) return { ext: `.${fallbackExt}`, mime: 'application/octet-stream' };
    return { ext: '.zip', mime: 'application/zip' };
  } catch {
    if (['docx', 'xlsx', 'pptx'].includes(fallbackExt)) {
      return { ext: `.${fallbackExt}`, mime: 'application/octet-stream' };
    }
    return { ext: '.zip', mime: 'application/zip' };
  }
}

// ── EXIF / image metadata ───────────────────────────────────────────────────

function sanitizeInlineMeta(value, maxLen = 512) {
  return String(value || '')
    .replace(/[\x00-\x1f\x7f]+/g, ' ')
    .trim()
    .slice(0, maxLen);
}

function readU16(buf, offset, le) { return le ? buf.readUInt16LE(offset) : buf.readUInt16BE(offset); }
function readU32(buf, offset, le) { return le ? buf.readUInt32LE(offset) : buf.readUInt32BE(offset); }

function readIfdValue(buf, tiffStart, le, type, count, valueOffset) {
  const SIZES = { 1:1, 2:1, 3:2, 4:4, 5:8, 7:1, 9:4, 10:8 };
  const sz = (SIZES[type] || 1) * count;
  if (sz <= 4) {
    if (valueOffset < 0 || valueOffset + sz > buf.length) return undefined;
    if (type === 2) {
      return sanitizeInlineMeta(buf.toString('ascii', valueOffset, valueOffset + count).replace(/\0+$/, ''));
    }
    if (type === 3) return readU16(buf, valueOffset, le);
    if (type === 4 || type === 9) return readU32(buf, valueOffset, le);
    return undefined;
  }
  if (valueOffset < 0 || valueOffset + 4 > buf.length) return undefined;
  const relOff = readU32(buf, valueOffset, le);
  const dataOff = tiffStart + relOff;
  if (dataOff < tiffStart) return undefined;
  if (type === 2) {
    const readLen = Math.min(count, 256);
    if (dataOff + readLen > buf.length) return undefined;
    return sanitizeInlineMeta(buf.toString('ascii', dataOff, dataOff + readLen).replace(/\0+$/, ''));
  }
  if (type === 5 && count === 1) {
    if (dataOff + 8 > buf.length) return undefined;
    const num = readU32(buf, dataOff, le);
    const den = readU32(buf, dataOff + 4, le);
    return den ? num / den : 0;
  }
  if (type === 10 && count === 1) {
    if (dataOff + 8 > buf.length) return undefined;
    const num = le ? buf.readInt32LE(dataOff) : buf.readInt32BE(dataOff);
    const den = le ? buf.readInt32LE(dataOff + 4) : buf.readInt32BE(dataOff + 4);
    return den ? num / den : 0;
  }
  return undefined;
}

function parseIfd(buf, tiffStart, ifdOffset, le, result, depth) {
  if (depth > 3 || ifdOffset < 0) return; // guard against circular/malicious IFD chains
  if (tiffStart + ifdOffset + 2 > buf.length) return;
  const count = readU16(buf, tiffStart + ifdOffset, le);
  if (count > 500) return; // safety guard
  for (let i = 0; i < count; i++) {
    const entryOff = tiffStart + ifdOffset + 2 + i * 12;
    if (entryOff + 12 > buf.length) break;
    const tag   = readU16(buf, entryOff, le);
    const type  = readU16(buf, entryOff + 2, le);
    const cnt   = readU32(buf, entryOff + 4, le);
    const vOff  = entryOff + 8;
    if (tag === 0x8769 || tag === 0x8825) {
      const subOff = readU32(buf, vOff, le);
      if (subOff >= 0 && tiffStart + subOff + 2 <= buf.length) {
        parseIfd(buf, tiffStart, subOff, le, result, depth + 1);
      }
    } else {
      const val = readIfdValue(buf, tiffStart, le, type, cnt, vOff);
      if (val !== undefined) result[tag] = val;
    }
  }
}

function extractJpegExif(buf) {
  if (buf.length < 12 || buf[0] !== 0xFF || buf[1] !== 0xD8) return {};
  let off = 2;
  while (off + 4 <= buf.length) {
    if (buf[off] !== 0xFF) break;
    const marker = buf[off + 1];
    if (marker === 0xD9 || (marker >= 0xD0 && marker <= 0xD7)) break;
    const segLen = buf.readUInt16BE(off + 2);
    if (segLen < 2) break; // malformed segment — stop parsing
    if (marker === 0xE1 && segLen > 10 && off + 10 <= buf.length) {
      const hdr = buf.toString('ascii', off + 4, off + 10);
      const tiffStart = off + 10;
      if (hdr === 'Exif\0\0' && tiffStart + 8 <= buf.length) {
        const bo = buf.toString('ascii', tiffStart, tiffStart + 2);
        const le = bo === 'II';
        const ifd0Off = readU32(buf, tiffStart + 4, le);
        const result = {};
        parseIfd(buf, tiffStart, ifd0Off, le, result, 0);
        return {
          ...(result[0x010E] ? { description: result[0x010E] } : {}),
          ...(result[0x0131] ? { software: result[0x0131] } : {}),
          ...(result[0x013B] ? { artist: result[0x013B] } : {}),
          ...(result[0x9003] ? { createDate: result[0x9003] } : {}),
          ...(result[0x829A] ? { exposureTime: String(result[0x829A]) } : {}),
          ...(result[0x8827] ? { iso: result[0x8827] } : {}),
        };
      }
    }
    off += 2 + segLen;
  }
  return {};
}

function extractPngText(buf) {
  const result = {};
  let off = 8; // skip PNG signature
  while (off + 8 <= buf.length) {
    const len = buf.readUInt32BE(off);
    if (off + 12 + len > buf.length) break; // bounds check for malformed PNG
    const type = buf.toString('ascii', off + 4, off + 8);
    if (type === 'tEXt' && len > 0) {
      const data = buf.slice(off + 8, off + 8 + Math.min(len, 2048));
      const sep = data.indexOf(0);
      if (sep > 0) {
        const key = data.toString('utf8', 0, sep);
        const val = sanitizeInlineMeta(data.toString('utf8', sep + 1));
        if (val) {
          if (key === 'Author')        result.artist = val;
          if (key === 'Description')   result.description = val;
          if (key === 'Creation Time') result.createDate = val;
        }
      }
    }
    if (type === 'IEND') break;
    off += 12 + len;
  }
  return result;
}

// ── Output helpers ──────────────────────────────────────────────────────────

function ensureOutputSize(markdown) {
  if (!markdown || typeof markdown !== 'string' || markdown.trim().length === 0) {
    throw new Error('Conversion returned empty result');
  }
  if (Buffer.byteLength(markdown, 'utf8') > MAX_OUTPUT_BYTES) {
    throw new Error('Converted output exceeds maximum size');
  }
  return markdown;
}

// ── HTML → Markdown (hardened) ──────────────────────────────────────────────

function decodeHtmlEntitiesOnce(s) {
  return s
    .replace(/&#(\d+);?/g, (_, dec) => {
      const cp = parseInt(dec, 10);
      return cp > 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : '';
    })
    .replace(/&#x([0-9a-f]+);?/gi, (_, hex) => {
      const cp = parseInt(hex, 16);
      return cp > 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : '';
    })
    .replace(/&colon;/gi, ':')
    .replace(/&tab;/gi, '\t')
    .replace(/&newline;/gi, '\n')
    .replace(/&amp;/gi, '&')
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>');
}

function sanitizeMarkdownUrl(rawUrl) {
  let trimmed = String(rawUrl || '').trim();
  if (!trimmed) return '';
  // Unwrap CommonMark angle-bracket URLs before inspection
  if (trimmed.startsWith('<') && trimmed.endsWith('>')) {
    trimmed = trimmed.slice(1, -1).trim();
  }
  // Normalize entity-encoded / control-char obfuscation to inspect scheme
  let normalized = decodeHtmlEntitiesOnce(decodeHtmlEntitiesOnce(trimmed));
  if (normalized.startsWith('<') && normalized.endsWith('>')) {
    normalized = normalized.slice(1, -1);
  }
  normalized = normalized.replace(/[\x00-\x20\x7f]/g, '');
  if (!normalized) return '';
  const colonIdx = normalized.indexOf(':');
  const slashIdx = normalized.search(/[/?#]/);
  if (colonIdx !== -1 && (slashIdx === -1 || colonIdx < slashIdx)) {
    const scheme = normalized.slice(0, colonIdx).toLowerCase();
    if (scheme !== 'http' && scheme !== 'https' && scheme !== 'mailto') {
      return '';
    }
  }
  // Percent-encode delimiters/whitespace so the destination cannot break out of
  // `(...)` or inject newlines/Markdown/HTML.
  return trimmed
    .replace(/[\x00-\x20\x7f]/g, (ch) => encodeURIComponent(ch))
    .replace(/[()<>]/g, (ch) => '%' + ch.charCodeAt(0).toString(16).toUpperCase());
}

function hasInlineLineThrough(style) {
  if (!style) return false;
  for (const decl of style.split(';')) {
    const colon = decl.indexOf(':');
    if (colon <= 0) continue;
    const prop = decl.slice(0, colon).trim().toLowerCase();
    if (prop === 'text-decoration' || prop === 'text-decoration-line') {
      if (/\bline-through\b/i.test(decl.slice(colon + 1))) return true;
    }
  }
  return false;
}

function trimTrailingLinesLinear(md) {
  const lines = md.split('\n');
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    let end = l.length;
    while (end > 0 && (l[end - 1] === ' ' || l[end - 1] === '\t')) end--;
    if (end !== l.length) lines[i] = l.slice(0, end);
  }
  return lines.join('\n');
}

function htmlToMarkdown(html) {
  const { TurndownService, gfm } = getTurndown();
  const turndown = new TurndownService({ headingStyle: 'atx', codeBlockStyle: 'fenced' });
  turndown.use(gfm);

  // Strip dangerous elements entirely (including their text content for script/style)
  turndown.remove([
    'script', 'style', 'iframe', 'noscript',
    'object', 'embed', 'applet', 'form',
  ]);

  // Checkbox input → [x] / [ ]
  turndown.addRule('checkbox', {
    filter: (node) => node.nodeName === 'INPUT' &&
      node.getAttribute('type') === 'checkbox',
    replacement: (_, node) =>
      node.getAttribute('checked') !== null ? '[x]' : '[ ]',
  });

  // Preserve <strike> and inline CSS line-through (synced from markitdown#2342).
  turndown.addRule('strikeCompat', {
    filter: (node) => {
      if (node.nodeName === 'STRIKE') return true;
      if (node.nodeName === 'DEL' || node.nodeName === 'S') return false;
      return hasInlineLineThrough(node.getAttribute?.('style') || '');
    },
    replacement: (content) => (content.trim() ? `~~${content}~~` : ''),
  });

  // Allowlist safe href/src protocols (http, https, mailto, relative paths)
  turndown.addRule('safeLink', {
    filter: 'a',
    replacement: (content, node) => {
      const safeHref = sanitizeMarkdownUrl(node.getAttribute('href') || '');
      if (!safeHref) return content || '';
      return content ? `[${content}](${safeHref})` : '';
    },
  });

  turndown.addRule('safeImage', {
    filter: 'img',
    replacement: (_, node) => {
      const rawSrc = (node.getAttribute('src') || '').trim();
      const rawDataSrc = (node.getAttribute('data-src') || '').trim();
      // Prefer data-src when src is missing or a placeholder data URI (synced from markitdown#2417).
      const chosen =
        rawDataSrc && (!rawSrc || rawSrc.toLowerCase().startsWith('data:'))
          ? rawDataSrc
          : rawSrc;
      const safeSrc = sanitizeMarkdownUrl(chosen);
      if (!safeSrc) return '';
      const alt = (node.getAttribute('alt') || '').replace(/[\[\]\r\n]/g, ' ');
      return `![${alt}](${safeSrc})`;
    },
  });

  let md = turndown.turndown(html || '');

  // Post-processing normalize (O(N) per-line right-trim avoids regex backtracking)
  md = trimTrailingLinesLinear(md);
  md = md.replace(/\n{3,}/g, '\n\n');             // max 2 consecutive blank lines
  return md;
}

// ── Table / CSV helpers ─────────────────────────────────────────────────────

function escapeTableCell(value) {
  if (value === null || value === undefined) return '';
  const text = value instanceof Date ? value.toISOString() : String(value);
  // Double any backslash run preceding a pipe before escaping the pipe (markitdown#2464).
  return text.replace(/\r?\n/g, '<br>').replace(/(?<!\\)(\\*)\|/g, '$1$1\\|').trim();
}

function rowsToMarkdownTable(rows, { keepBlankRows = false } = {}) {
  if (rows.length > MAX_TABLE_ROWS) {
    throw conversionInputError(`Table exceeds ${MAX_TABLE_ROWS} rows`);
  }
  const cleaned = rows.map(row => {
    if (row.length > MAX_TABLE_COLS) {
      throw conversionInputError(`Table exceeds ${MAX_TABLE_COLS} columns`);
    }
    return row.map(escapeTableCell);
  });
  // Blank-row policy: the shared table builder drops fully-blank rows (XLSX /
  // PPTX export artifacts). CSV callers pass keepBlankRows instead — they trim
  // OUTER blank rows and KEEP interior ones as empty table rows (the
  // markitdown#2303 policy; a blank CSV line may be part of the data).
  if (!keepBlankRows) {
    for (let i = cleaned.length - 1; i >= 0; i--) {
      if (!cleaned[i].some(cell => cell.length > 0)) cleaned.splice(i, 1);
    }
  }
  if (cleaned.length === 0) return '';

  let width = 0;
  for (const row of cleaned) {
    if (row.length > width) width = row.length;
  }
  if (cleaned.length * width > MAX_TABLE_CELLS) {
    throw conversionInputError(`Table exceeds ${MAX_TABLE_CELLS} total cells`);
  }
  for (const row of cleaned) {
    while (row.length < width) row.push('');
  }

  const header = cleaned[0];
  const body = cleaned.slice(1);
  const separator = Array.from({ length: width }, () => '---');
  return [
    `| ${header.join(' | ')} |`,
    `| ${separator.join(' | ')} |`,
    ...body.map(row => `| ${row.join(' | ')} |`),
  ].join('\n');
}

function parseCsv(text) {
  const rows = [];
  let row = [];
  let cell = '';
  let inQuotes = false;

  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    const next = text[i + 1];

    if (inQuotes) {
      if (ch === '"' && next === '"') {
        cell += '"';
        i++;
      } else if (ch === '"') {
        inQuotes = false;
      } else {
        cell += ch;
      }
      continue;
    }

    if (ch === '"') {
      inQuotes = true;
    } else if (ch === ',') {
      row.push(cell);
      cell = '';
    } else if (ch === '\r' || ch === '\n') {
      // Support CR-only, CRLF, and LF line endings uniformly (synced from markitdown#2412).
      if (ch === '\r' && next === '\n') i++;
      row.push(cell);
      rows.push(row);
      row = [];
      cell = '';
    } else {
      cell += ch;
    }
  }

  row.push(cell);
  rows.push(row);
  return rows;
}

function fenced(language, content) {
  const body = String(content || '').trim();
  let maxRun = 2;
  let run = 0;
  for (let i = 0; i < body.length; i++) {
    if (body.charCodeAt(i) === 96 /* ` */) {
      run++;
      if (run > maxRun) maxRun = run;
    } else {
      run = 0;
    }
  }
  const fence = '`'.repeat(maxRun + 1);
  return `${fence}${language}\n${body}\n${fence}`;
}

// Excel and other tools prepend a UTF-8 BOM to CSV exports; strip it so it
// does not end up inside the first header cell. (Synced from markitdown#2303.)
function stripUtf8Bom(text) {
  return text.charCodeAt(0) === 0xfeff ? text.slice(1) : text;
}

// Remove blank rows from the beginning and end, and immediately after the
// header, in place. Interior blank rows are KEPT — they render as empty table
// rows and may be part of the data. Same policy as markitdown#2303. A row is
// blank when no cell is non-empty; parseCsv yields `['']`-shaped rows for
// blank input lines, Python csv.reader yields `[]` — both are blank here.
function trimOuterBlankRows(rows) {
  const isBlank = row => !row.some(cell => String(cell).length > 0);
  // Batch-remove leading, post-header, and trailing blank runs in O(n) (markitdown@f0c5d01).
  let start = 0;
  while (start < rows.length && isBlank(rows[start])) start++;
  if (start === rows.length) {
    rows.length = 0;
    return;
  }
  const headerIndex = start;
  let bodyStart = start + 1;
  while (bodyStart < rows.length && isBlank(rows[bodyStart])) bodyStart++;
  let end = rows.length;
  while (end > bodyStart && isBlank(rows[end - 1])) end--;
  rows.splice(end);
  if (bodyStart > headerIndex + 1) rows.splice(headerIndex + 1, bodyStart - headerIndex - 1);
  if (headerIndex > 0) rows.splice(0, headerIndex);
}

// ── OOXML / PPTX helpers (strict O(N) linear XML scanner) ───────────────────

function decodeXmlEntities(str) {
  if (!str || str.indexOf('&') === -1) return str;
  return str
    .replace(/&#(\d+);/g, (_, d) => {
      const cp = parseInt(d, 10);
      return cp > 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : '';
    })
    .replace(/&#x([0-9a-f]+);/gi, (_, h) => {
      const cp = parseInt(h, 16);
      return cp > 0 && cp <= 0x10ffff ? String.fromCodePoint(cp) : '';
    })
    .replace(/&(lt|gt|quot|apos|amp);/g, (_, name) =>
      name === 'lt' ? '<' : name === 'gt' ? '>' : name === 'quot' ? '"' : name === 'apos' ? "'" : '&'
    );
}

/**
 * Find non-overlapping top-level occurrences of `<tagName ...>...</tagName>`
 * (or self-closing `<tagName .../>`) in O(N) time with zero regex backtracking.
 */
function findXmlElements(xml, tagName) {
  const results = [];
  const openToken = `<${tagName}`;
  const closeToken = `</${tagName}>`;
  const tagLen = tagName.length;
  let pos = 0;

  while (pos < xml.length) {
    const start = xml.indexOf(openToken, pos);
    if (start === -1) break;
    const afterName = xml.charCodeAt(start + 1 + tagLen);
    if (
      afterName !== 62 /* > */ &&
      afterName !== 47 /* / */ &&
      afterName !== 32 /* space */ &&
      afterName !== 9 &&
      afterName !== 10 &&
      afterName !== 13
    ) {
      pos = start + openToken.length;
      continue;
    }
    const gt = xml.indexOf('>', start + 1 + tagLen);
    if (gt === -1) break;
    const selfClosing = xml.charCodeAt(gt - 1) === 47;
    const attrs = xml.slice(start + 1 + tagLen, selfClosing ? gt - 1 : gt);
    if (selfClosing) {
      results.push({ attrs, inner: '', end: gt + 1 });
      pos = gt + 1;
      continue;
    }
    // Track nesting depth so nested elements of the same tag close accurately
    let depth = 1;
    let cursor = gt + 1;
    while (depth > 0 && cursor < xml.length) {
      const nextOpen = xml.indexOf(openToken, cursor);
      const nextClose = xml.indexOf(closeToken, cursor);
      if (nextClose === -1) break;
      if (nextOpen !== -1 && nextOpen < nextClose) {
        const ch = xml.charCodeAt(nextOpen + 1 + tagLen);
        if (ch === 62 || ch === 32 || ch === 9 || ch === 10 || ch === 13) {
          const openGt = xml.indexOf('>', nextOpen + 1 + tagLen);
          if (openGt !== -1 && xml.charCodeAt(openGt - 1) !== 47) depth++;
          cursor = openGt !== -1 ? openGt + 1 : nextOpen + openToken.length;
        } else {
          cursor = nextOpen + openToken.length;
        }
      } else {
        depth--;
        if (depth === 0) {
          results.push({ attrs, inner: xml.slice(gt + 1, nextClose), end: nextClose + closeToken.length });
          pos = nextClose + closeToken.length;
          break;
        }
        cursor = nextClose + closeToken.length;
      }
    }
    if (depth > 0) break; // unclosed tag — stop cleanly in O(N)
  }
  return results;
}

function hasPhType(xml, typeSet) {
  for (const el of findXmlElements(xml, 'p:ph')) {
    const m = el.attrs.match(/\btype\s*=\s*(?:"([^"]*)"|'([^']*)')/);
    const val = m ? (m[1] ?? m[2] ?? '') : '';
    if (typeSet.has(val)) return true;
  }
  return false;
}

const TITLE_PH_TYPES = new Set(['ctrTitle', 'title']);
const SLDIMG_PH_TYPES = new Set(['sldImg']);

function extractTexts(xml) {
  const texts = [];
  for (const el of findXmlElements(xml, 'a:t')) {
    const t = decodeXmlEntities(el.inner).trim();
    if (t) texts.push(t);
  }
  return texts;
}

function extractTable(tableXml) {
  const rows = [];
  for (const tr of findXmlElements(tableXml, 'a:tr')) {
    const cells = [];
    for (const tc of findXmlElements(tr.inner, 'a:tc')) {
      cells.push(extractTexts(tc.inner).join(' '));
    }
    rows.push(cells);
  }
  return rowsToMarkdownTable(rows);
}

// ── Individual converters ───────────────────────────────────────────────────

async function convertPdf(buffer) {
  // pdf-parse v2 exposes a PDFParse class (v1's default-export function was
  // removed). Construct with { data }, disable eval(), call getText(), then release.
  const PDFParse = getPdfParse();
  const parser = new PDFParse({
    data: new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength),
    isEvalSupported: false,
  });
  try {
    const result = await parser.getText();
    return result.text || '';
  } finally {
    await parser.destroy().catch(() => {});
  }
}

// ── Archive bomb guard ─────────────────────────────────────────────────────
//
// OOXML files (.docx/.xlsx/.pptx) are ZIP containers, and the parse libraries
// decompress entries straight into memory — read-excel-file does it inside a
// nested worker (worker-f) this process holds no handle on. That memory is
// ArrayBuffer-backed external memory, so `resourceLimits` does NOT bound it:
// an OOM here kills the whole container, not just the offending worker.
//
// The uncompressed sizes recorded in the central directory are
// attacker-controlled and can lie, so a single cheap pre-flight can never be
// sufficient on its own. Two layers:
//
//   1. Declared-size pre-flight — central-directory uncompressed sizes are
//      capped per-entry and in total, with a compression-ratio check. Cheap:
//      getEntries() parses only the central directory, no decompression.
//   2. Actual-decompression verification — every entry is inflated through a
//      streaming pipe whose cumulative output is capped; chunks are counted
//      and discarded, never materialized. A declaration that lies about its
//      sizes is caught the moment real output crosses the cap, so the
//      libraries' later, un-instrumented decompression can never exceed what
//      we already measured.
//
// The cap is CONVERT_MAX_BYTES (workerData.maxBytes). Cost: OOXML archives
// are decompressed once for verification and once for parsing — acceptable
// inside a worker thread with a 60s timeout.
const LOCHDR = 30;
const LOCSIG = 0x04034b50; // "PK\003\004"
const METHOD_STORED = 0;
const METHOD_DEFLATE = 8;
const MAX_XLSX_ROW = 100000;
const MAX_XLSX_COL = 1000;
const MAX_XLSX_CELLS = 2000000;

function colLettersToIndex(letters) {
  let n = 0;
  for (let i = 0; i < letters.length; i++) {
    n = n * 26 + (letters.charCodeAt(i) - 64);
    if (n > MAX_XLSX_COL) return n;
  }
  return n;
}

function assertSafeXlsxWorksheetXml(data) {
  const xml = data.toString('utf8');
  let maxRow = 0;
  let maxCol = 0;
  const rowRe = /<row\b[^>]*?\br="(\d{1,7})"/g;
  let m;
  while ((m = rowRe.exec(xml)) !== null) {
    const r = Number(m[1]);
    if (r > MAX_XLSX_ROW) {
      throw conversionInputError(`XLSX worksheet row ${r} exceeds ${MAX_XLSX_ROW} limit`);
    }
    if (r > maxRow) maxRow = r;
  }
  const cellRe = /<c\b[^>]*?\br="([A-Z]{1,3})(\d{1,7})"/g;
  while ((m = cellRe.exec(xml)) !== null) {
    const col = colLettersToIndex(m[1]);
    const row = Number(m[2]);
    if (col > MAX_XLSX_COL) {
      throw conversionInputError(`XLSX worksheet column ${m[1]} exceeds ${MAX_XLSX_COL} limit`);
    }
    if (row > MAX_XLSX_ROW) {
      throw conversionInputError(`XLSX worksheet row ${row} exceeds ${MAX_XLSX_ROW} limit`);
    }
    if (col > maxCol) maxCol = col;
    if (row > maxRow) maxRow = row;
  }
  if (maxRow * maxCol > MAX_XLSX_CELLS) {
    throw conversionInputError(`XLSX worksheet sparse grid exceeds ${MAX_XLSX_CELLS} cells`);
  }
}

function localDataStart(buf, offset) {
  if (offset < 0 || offset + LOCHDR > buf.length) return null;
  if (buf.readUInt32LE(offset) !== LOCSIG) return null;
  const fnameLen = buf.readUInt16LE(offset + 26);
  const extraLen = buf.readUInt16LE(offset + 28);
  return offset + LOCHDR + fnameLen + extraLen;
}

/**
 * Stream-inflate raw deflate data under a hard output ceiling and return the
 * inflated Buffer. Rejects with CONVERSION_INPUT_ERROR the moment real output
 * crosses `cap` so memory stays strictly bounded.
 */
function inflateRawBounded(raw, cap) {
  return new Promise((resolve, reject) => {
    let total = 0;
    const chunks = [];
    let settled = false;
    const inflate = zlib.createInflateRaw();
    inflate.on('data', (chunk) => {
      if (settled) return;
      total += chunk.length;
      if (total > cap) {
        settled = true;
        chunks.length = 0;
        inflate.destroy();
        reject(
          conversionInputError(`archive entry decompresses beyond ${cap} bytes`)
        );
        return;
      }
      chunks.push(chunk);
    });
    inflate.on('end', () => {
      if (settled) return;
      settled = true;
      resolve(Buffer.concat(chunks, total));
    });
    inflate.on('error', (err) => {
      if (settled) return;
      settled = true;
      chunks.length = 0;
      reject(conversionInputError(`corrupt archive data: ${err.message}`));
    });
    inflate.end(raw);
  });
}

/**
 * Validate every ZIP entry against size/ratio caps, inflate once under strict
 * bounds, and rebuild a canonical clean ZIP buffer without hidden local headers
 * or mismatched data descriptors that streaming unzippers might trust blindly.
 */
async function sanitizeArchive(buffer, label, { buildZip = true, onEntry = null } = {}) {
  const AdmZip = getAdmZip();
  let zip;
  try {
    zip = new AdmZip(buffer);
  } catch {
    throw conversionInputError(`${label}: not a readable ZIP archive`);
  }
  const buf = buffer;
  const entryCount = zip.getEntryCount();
  if (entryCount > MAX_ARCHIVE_ENTRIES) {
    throw conversionInputError(`${label}: too many archive entries (${entryCount})`);
  }
  const entries = zip.getEntries();
  if (entries.length > MAX_ARCHIVE_ENTRIES) {
    throw conversionInputError(`${label}: too many archive entries (${entries.length})`);
  }

  const cleanZip = buildZip ? new AdmZip() : null;
  const entriesMap = buildZip ? null : new Map();
  let total = 0;

  for (const e of entries) {
    const declared = Number(e.header && e.header.size) || 0;
    const compressed = Number(e.header && e.header.compressedSize) || 0;

    if (declared > MAX_ENTRY_UNCOMPRESSED_BYTES) {
      throw conversionInputError(`${label}: entry declares ${declared} uncompressed bytes`);
    }
    if (declared && compressed && declared / compressed > MAX_ENTRY_COMPRESSION_RATIO) {
      throw conversionInputError(`${label}: entry has an implausible compression ratio`);
    }
    if (e.header && e.header.encrypted) {
      throw conversionInputError(`${label}: encrypted archive entries are not supported`);
    }
    if (e.isDirectory) continue;

    let data;
    if (!compressed) {
      if (declared > 0) {
        throw conversionInputError(`${label}: entry declares bytes with zero compressed length`);
      }
      data = Buffer.alloc(0);
    } else {
      const start = localDataStart(buf, Number(e.header.offset));
      if (start == null || start + compressed > buf.length) {
        throw conversionInputError(`${label}: corrupt local file header`);
      }
      const raw = buf.subarray(start, start + compressed);
      const method = Number(e.header.method);
      const remaining = MAX_TOTAL_UNCOMPRESSED_BYTES - total;
      const ratioCap = compressed * MAX_ENTRY_COMPRESSION_RATIO;
      const entryCap = Math.min(MAX_ENTRY_UNCOMPRESSED_BYTES, remaining, ratioCap);
      if (method === METHOD_STORED) {
        if (raw.length > entryCap) {
          throw conversionInputError(
            `${label}: archive decompresses beyond ${MAX_TOTAL_UNCOMPRESSED_BYTES} bytes in total`
          );
        }
        data = Buffer.from(raw);
      } else if (method === METHOD_DEFLATE) {
        data = await inflateRawBounded(raw, entryCap);
      } else {
        throw conversionInputError(`${label}: unsupported compression method ${method}`);
      }
      if (data.length / compressed > MAX_ENTRY_COMPRESSION_RATIO) {
        throw conversionInputError(`${label}: entry exceeds compression ratio limit`);
      }
    }

    total += data.length;
    if (total > MAX_TOTAL_UNCOMPRESSED_BYTES) {
      throw conversionInputError(
        `${label}: archive decompresses beyond ${MAX_TOTAL_UNCOMPRESSED_BYTES} bytes in total`
      );
    }
    if (onEntry) onEntry(e.entryName, data);
    if (cleanZip) cleanZip.addFile(e.entryName, data);
    if (entriesMap) entriesMap.set(e.entryName, data);
  }

  return { cleanBuffer: cleanZip ? cleanZip.toBuffer() : null, entriesMap };
}

async function convertDocx(buffer) {
  const { cleanBuffer } = await sanitizeArchive(buffer, 'DOCX');
  const mammoth = getMammoth();
  const result = await mammoth.convertToHtml({
    buffer: cleanBuffer,
    // Skip inline base64 data-URI encoding — safeImage strips data URIs anyway.
    convertImage: mammoth.images.imgElement(() => Promise.resolve({ src: '' })),
  });
  return htmlToMarkdown(result.value);
}

async function convertXlsx(buffer) {
  const { cleanBuffer } = await sanitizeArchive(buffer, 'XLSX', {
    onEntry(name, data) {
      if (/^xl\/worksheets\/sheet\d+\.xml$/i.test(name)) {
        assertSafeXlsxWorksheetXml(data);
      }
    },
  });
  const readExcelFile = getReadExcelFile();
  const sheetsResult = await readExcelFile(cleanBuffer);
  return sheetsResult
    .map(({ sheet, data }) => {
      const table = rowsToMarkdownTable(data || []);
      const safeTitle = sanitizeInlineMeta(sheet, 128) || 'Sheet';
      return table ? `## ${safeTitle}\n\n${table}` : '';
    })
    .filter(Boolean)
    .join('\n\n');
}

async function convertPptx(buffer) {
  const { entriesMap } = await sanitizeArchive(buffer, 'PPTX', { buildZip: false });

  // Collect and sort slide entries
  const slideEntries = Array.from(entriesMap.entries())
    .filter(([name]) => /^ppt\/slides\/slide\d+\.xml$/i.test(name))
    .sort(([a], [b]) => {
      const numA = parseInt(a.match(/slide(\d+)\.xml$/i)?.[1] || '0', 10);
      const numB = parseInt(b.match(/slide(\d+)\.xml$/i)?.[1] || '0', 10);
      return numA - numB;
    });

  if (slideEntries.length === 0) {
    throw new Error('No slide content found in PPTX');
  }

  const slides = [];

  for (const [entryName, data] of slideEntries) {
    const xml = data.toString('utf8');
    const slideNum = entryName.match(/slide(\d+)\.xml$/i)?.[1] || '?';
    const slide = { num: slideNum, title: '', tables: [], texts: [] };

    // 1) Extract tables from <a:tbl>
    for (const tbl of findXmlElements(xml, 'a:tbl')) {
      const table = extractTable(tbl.inner);
      if (table) slide.tables.push(table);
    }

    // 2) Extract first title shape + body text in a single pass
    const allTexts = [];
    let titleFound = false;
    for (const sp of findXmlElements(xml, 'p:sp')) {
      if (hasPhType(sp.inner, TITLE_PH_TYPES)) {
        if (!titleFound) {
          slide.title = extractTexts(sp.inner).join(' ');
          titleFound = true;
        }
        continue;
      }
      allTexts.push(...extractTexts(sp.inner));
    }
    // Deduplicate title text from body
    slide.texts = slide.title
      ? allTexts.filter(t => t !== slide.title)
      : allTexts;

    slides.push(slide);
  }

  // 4) Extract notes from notesSlide files
  for (const slide of slides) {
    const notesData = entriesMap.get(`ppt/notesSlides/notesSlide${slide.num}.xml`);
    if (notesData) {
      const nxml = notesData.toString('utf8');
      const texts = [];
      for (const sp of findXmlElements(nxml, 'p:sp')) {
        // Skip "Slide N" placeholder that PPT auto-inserts
        if (hasPhType(sp.inner, SLDIMG_PH_TYPES)) continue;
        const t = extractTexts(sp.inner);
        for (const txt of t) {
          if (txt && !/^\d+$/.test(txt.trim())) texts.push(txt);
        }
      }
      if (texts.length) slide.notes = texts;
    }
  }

  // 5) Assemble markdown
  const sections = [];
  for (const s of slides) {
    const parts = [];
    if (s.title) {
      parts.push(`## ${s.title}\n`);
    } else {
      parts.push(`<!-- Slide ${s.num} -->\n`);
    }
    for (const table of s.tables) {
      parts.push(table);
    }
    if (s.texts.length) {
      parts.push(s.texts.join('\n\n'));
    }
    if (s.notes) {
      parts.push(`> **Notes:**\n> ${s.notes.join('\n> ')}`);
    }
    sections.push(parts.join('\n\n'));
  }

  return sections.join('\n\n---\n\n');
}

function extractImageDimensions(buf) {
  // PNG: width & height in IHDR chunk at offset 16 and 20 (big-endian 32-bit uint)
  if (
    buf.length >= 24 &&
    buf[0] === 0x89 && buf[1] === 0x50 && buf[2] === 0x4e && buf[3] === 0x47 &&
    buf[4] === 0x0d && buf[5] === 0x0a && buf[6] === 0x1a && buf[7] === 0x0a
  ) {
    return { type: 'png', width: buf.readUInt32BE(16), height: buf.readUInt32BE(20) };
  }

  // GIF: width & height at offset 6 and 8 (little-endian 16-bit uint)
  if (
    buf.length >= 10 &&
    (buf.toString('ascii', 0, 6) === 'GIF87a' || buf.toString('ascii', 0, 6) === 'GIF89a')
  ) {
    return { type: 'gif', width: buf.readUInt16LE(6), height: buf.readUInt16LE(8) };
  }

  // JPEG: scan SOF markers (SOF0=0xC0, SOF1=0xC1, SOF2=0xC2, SOF3=0xC3)
  if (buf.length >= 3 && buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) {
    let off = 2;
    while (off + 4 <= buf.length) {
      if (buf[off] !== 0xff) break;
      const marker = buf[off + 1];
      if (marker === 0xd9 || (marker >= 0xd0 && marker <= 0xd7)) break;
      const len = buf.readUInt16BE(off + 2);
      if (len < 2) break;
      if (marker >= 0xc0 && marker <= 0xc3 && off + 9 <= buf.length) {
        return {
          type: 'jpg',
          height: buf.readUInt16BE(off + 5),
          width: buf.readUInt16BE(off + 7),
        };
      }
      off += 2 + len;
    }
    throw new Error('Invalid or truncated JPEG image');
  }

  return { type: 'image', width: '?', height: '?' };
}

async function convertImage(buffer, originalName) {
  const buf = buffer;
  const dims = extractImageDimensions(buf);

  const lines = [
    `# ${originalName || 'image'}`,
    '',
    `- **MIME**: ${dims.type || 'image'}`,
    `- **Dimensions**: ${dims.width || '?'} x ${dims.height || '?'}`,
  ];

  // EXIF metadata (JPEG) or tEXt chunks (PNG)
  let meta = {};
  try {
    if (dims.type === 'jpg') {
      meta = extractJpegExif(buf);
    } else if (dims.type === 'png') {
      meta = extractPngText(buf);
    }
  } catch { /* EXIF is best-effort */ }

  if (meta.createDate)   lines.push(`- **Created**: ${meta.createDate}`);
  if (meta.artist)       lines.push(`- **Artist**: ${meta.artist}`);
  if (meta.description)  lines.push(`- **Description**: ${meta.description}`);
  if (meta.software)     lines.push(`- **Software**: ${meta.software}`);
  if (meta.iso)          lines.push(`- **ISO**: ${meta.iso}`);
  if (meta.exposureTime) lines.push(`- **Exposure**: ${meta.exposureTime}`);

  return lines.join('\n');
}

// ── Main converter dispatcher ───────────────────────────────────────────────

async function runWithInputError(label, fn) {
  try {
    return await fn();
  } catch (e) {
    if (e.code === 'CONVERSION_INPUT_ERROR') throw e;
    throw conversionInputError(`${label} conversion failed: ${e.message}`);
  }
}

async function convert(buffer, mimeType, originalName) {
  // Use content sniffing to determine actual file type
  const detected = detectFileType(buffer, originalName, mimeType);
  const effectiveExt = detected.ext;

  const text = () => decodeText(buffer);

  if (effectiveExt === '.txt' || effectiveExt === '.log') return text();
  if (effectiveExt === '.csv') {
    return runWithInputError('CSV', () => {
      // Synced from markitdown#2303: strip the UTF-8 BOM, trim outer blank rows
      // (and the one right after the header), and KEEP interior blank rows as
      // empty table rows.
      const csvRows = parseCsv(stripUtf8Bom(text()));
      trimOuterBlankRows(csvRows);
      return rowsToMarkdownTable(csvRows, { keepBlankRows: true });
    });
  }
  if (effectiveExt === '.html') return htmlToMarkdown(text());
  if (effectiveExt === '.json') {
    try {
      return fenced('json', JSON.stringify(JSON.parse(text()), null, 2));
    } catch {
      return fenced('json', text());
    }
  }
  if (effectiveExt === '.xml') return fenced('xml', text());
  if (['.yaml', '.yml'].includes(effectiveExt)) return fenced('yaml', text());
  if (effectiveExt === '.pdf') return runWithInputError('PDF', () => convertPdf(buffer));
  if (effectiveExt === '.docx') return runWithInputError('DOCX', () => convertDocx(buffer));
  if (effectiveExt === '.xlsx') return runWithInputError('XLSX', () => convertXlsx(buffer));
  if (effectiveExt === '.pptx') return runWithInputError('PPTX', () => convertPptx(buffer));
  if (['.jpg', '.png', '.gif'].includes(effectiveExt)) {
    return runWithInputError('Image', () => convertImage(buffer, originalName));
  }

  throw new Error('UNSUPPORTED_FILE_TYPE');
}

(async () => {
  try {
    const { buffer: raw, mimeType, originalName } = workerData;
    const buffer = Buffer.isBuffer(raw)
      ? raw
      : Buffer.from(raw.buffer, raw.byteOffset, raw.byteLength);
    const markdown = ensureOutputSize(await convert(buffer, mimeType, originalName));
    parentPort.postMessage({ ok: true, markdown });
  } catch (e) {
    parentPort.postMessage({ ok: false, error: e.message, code: e.code || 'CONVERSION_FAILED' });
  }
})();
