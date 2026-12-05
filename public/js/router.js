/**
 * CoMark-Notepad — Hash router (revision-history-and-trash.md §5.8, R7)
 *
 * Pure frontend, zero dependencies: `#/pad/<id>` deep-links to a pad,
 * `#/trash` opens the trash panel, and the browser back/forward buttons
 * navigate between pads. The URL is the single source of truth (AD11) —
 * nothing is persisted to localStorage, and old hash-less links keep
 * working exactly as before.
 *
 * Loop safety without a suppress flag: switchPad() writes the hash AFTER a
 * user-initiated switch; the hashchange handler then calls switchPad again,
 * which early-returns when the pad is already current. Assigning a hash the
 * URL already carries fires no hashchange, so back/forward navigation never
 * rewrites history.
 */

import { state } from './core.js';
import { switchPad } from './pads.js';
import { showTrashModal } from './history.js';

const PAD_HASH_RE = /^#\/pad\/(\d+)$/;

function parseHash() {
  const hash = location.hash;
  const padMatch = hash.match(PAD_HASH_RE);
  if (padMatch) return { view: 'pad', padId: Number(padMatch[1]) };
  if (hash === '#/trash') return { view: 'trash' };
  return null;
}

/**
 * Apply the current hash, if any. Returns true when the hash initiated a pad
 * switch (so the caller can skip its default pad load); false otherwise
 * (no hash, invalid hash, already-current pad, or trash view).
 */
export function applyRoute() {
  const route = parseHash();
  if (!route) return false;
  if (route.view === 'trash') {
    showTrashModal();
    return false;
  }
  // Deep link to an unknown / inaccessible pad (stale bookmark, revoked
  // invite): fall back to the default view silently — no error, no blank page.
  if (!state.pads.some((p) => Number(p.id) === route.padId)) {
    clearHash();
    return false;
  }
  if (route.padId !== state.currentPadId) {
    switchPad(route.padId);
    return true;
  }
  return false;
}

function clearHash() {
  // replaceState: an invalid link must not pollute the history stack.
  history.replaceState(null, '', location.pathname + location.search);
}

/**
 * Reflect a user-initiated pad switch in the URL. Pushes a new history entry
 * so back/forward can navigate pads. A no-op when the hash already names this
 * pad — which is exactly the back/forward-driven path.
 */
export function syncHashForPad(padId) {
  const wanted = `#/pad/${padId}`;
  if (location.hash === wanted) return;
  location.hash = wanted;
}

export function initRouter() {
  window.addEventListener('hashchange', applyRoute);
}
