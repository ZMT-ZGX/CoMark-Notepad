'use strict';

const os = require('os');
const path = require('path');
const fsp = require('fs').promises;
const { BadRequestError } = require('./errors');

function getLanIP() {
  const interfaces = os.networkInterfaces();
  if (!interfaces) return 'localhost';
  const names = Object.keys(interfaces);
  for (let i = 0; i < names.length; i++) {
    const ifaces = interfaces[names[i]];
    if (!ifaces) continue;
    for (let j = 0; j < ifaces.length; j++) {
      const iface = ifaces[j];
      if (!iface) continue;
      if (iface.family === 'IPv4' && !iface.internal && !iface.address.startsWith('169.254.')) {
        return iface.address;
      }
    }
  }
  return 'localhost';
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB'];
  let value = bytes;
  let idx = -1;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx++;
  }
  return `${Number.isInteger(value) ? value : value.toFixed(1)} ${units[idx]}`;
}

function downloadBasename(name: string | undefined | null, fallback = 'file') {
  const segments = String(name || fallback)
    .replace(/\\/g, '/')
    .split('/');
  const base = segments[segments.length - 1] || fallback;
  return base.replace(/[\0\r\n]/g, '_') || fallback;
}

function encodeRFC5987(value: string): string {
  return encodeURIComponent(value).replace(
    /['()*]/g,
    (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase()
  );
}

function contentDisposition(disposition: string, filename: string | undefined | null): string {
  const name = downloadBasename(filename);
  const ascii =
    name
      .normalize('NFKD')
      .replace(/[\u0300-\u036f]/g, '')
      .replace(/[^\x20-\x7E]/g, '_')
      .replace(/["\\;]/g, '_')
      .trim() || 'file';
  return `${disposition}; filename="${ascii}"; filename*=UTF-8''${encodeRFC5987(name)}`;
}

// Best-effort unlink: the common failure is ENOENT ("already removed"), and
// every caller treats a failed removal as non-fatal, so the error handling
// lives here instead of being repeated at each call site.
async function safeUnlink(filepath: string): Promise<void> {
  try {
    await fsp.unlink(filepath);
  } catch {
    /* file may have already been removed */
  }
}

/**
 * Resolve a stored filename strictly within `filesDir` (prevents path traversal).
 */
function resolveSafeFilePath(filesDir: string, filename: string): string {
  if (
    !filename ||
    typeof filename !== 'string' ||
    path.basename(filename) !== filename ||
    filename === '.' ||
    filename === '..'
  ) {
    throw BadRequestError('Invalid filename');
  }
  const base = path.resolve(filesDir);
  const resolved = path.resolve(base, filename);
  if (!resolved.startsWith(base + path.sep)) {
    throw BadRequestError('Invalid file path');
  }
  return resolved;
}

/**
 * Build a length-bounded on-disk filename (`<= 180` ASCII chars + id prefix) so
 * long original names or `.part` suffixes never trigger ENAMETOOLONG.
 */
function safeDiskName(id: string, originalName: string, extOverride?: string): string {
  const ext =
    extOverride ??
    path
      .extname(originalName)
      .replace(/[^a-zA-Z0-9._-]/g, '')
      .slice(0, 20);
  const rawBase = extOverride
    ? path.basename(originalName, path.extname(originalName))
    : path.basename(originalName, path.extname(originalName));
  const cleanBase = rawBase.replace(/[^a-zA-Z0-9._-]/g, '_') || 'file';
  const maxBaseLen = Math.max(16, 180 - id.length - 1 - ext.length);
  const boundedBase = cleanBase.slice(0, maxBaseLen) || 'file';
  return `${id}_${boundedBase}${ext}`;
}

module.exports = {
  getLanIP,
  formatBytes,
  downloadBasename,
  contentDisposition,
  safeUnlink,
  resolveSafeFilePath,
  safeDiskName,
};
