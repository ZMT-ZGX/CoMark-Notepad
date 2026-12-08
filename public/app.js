/**
 * CoMark-Notepad — Entry module
 *
 * Orchestrates initialization of all sub-modules and wires cross-module
 * dependencies (e.g. visibility change handler that touches both files and
 * websocket modules).
 */

import { state, $ } from './js/core.js';
import { initTheme } from './js/theme.js';
import { loadPadContent, refreshPads, initLockButton, selectInitialPad } from './js/pads.js';
import { initFileSearch, initFileUpload, startTimeLabelUpdater, stopTimeLabelUpdater } from './js/files.js';
import { initPasswordModal, initUnlockModal } from './js/modals.js';
import { initInvitation } from './js/invitation.js';
import { initIdentity, connectWS, loadConvertCapabilitiesUI, reconnectNow } from './js/ws.js';
import { initTextSync } from './js/text-sync.js';
import { initQR } from './js/qr.js';
import { initExport, initBeforeUnload } from './js/export.js';
import { initShortcuts } from './js/shortcuts.js';
import { initGestures, reinitGesturesOnResize } from './js/gestures.js';
import { initSearch } from './js/search.js';
import { initWriteAccess } from './js/write-access.js';
import { initPresence } from './js/presence.js';
import { initPreview } from './js/preview.js';
import { initHistory } from './js/history.js';
import { initRouter, applyRoute } from './js/router.js';
import { initOrganizer } from './js/organizer.js';
import { initEditorUx } from './js/editor-ux.js';

// --- Mobile & visual viewport detection ---
function updateMobileClass() {
  document.documentElement.classList.toggle('is-mobile', window.innerWidth <= 600);
}
function syncVisualViewport() {
  const vv = window.visualViewport;
  const height = vv ? vv.height : window.innerHeight;
  const top = vv ? vv.offsetTop : 0;
  document.documentElement.style.setProperty('--vvh', `${Math.round(height)}px`);
  document.documentElement.style.setProperty('--vvt', `${Math.round(top)}px`);
}
updateMobileClass();
syncVisualViewport();

if (window.visualViewport) {
  window.visualViewport.addEventListener('resize', syncVisualViewport);
  window.visualViewport.addEventListener('scroll', syncVisualViewport);
}

let resizeTimer;
window.addEventListener('resize', () => {
  syncVisualViewport();
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => {
    updateMobileClass();
    reinitGesturesOnResize();
  }, 150);
});
window.addEventListener('orientationchange', () => {
  clearTimeout(resizeTimer);
  resizeTimer = setTimeout(() => {
    updateMobileClass();
    reinitGesturesOnResize();
  }, 300);
});

// --- Visibility change (coordinates files + ws modules) ---
document.addEventListener('visibilitychange', async () => {
  if (document.hidden) {
    stopTimeLabelUpdater();
  } else {
    startTimeLabelUpdater();
    await refreshPads();
  selectInitialPad();
    if (state.currentPadId != null && state.pads.some((p) => p.id === state.currentPadId)) {
      if (state.ws && !state.ws._stopped && state.ws.readyState !== WebSocket.OPEN) connectWS();
    }
  }
});

// --- Init ---
async function init() {
  // Independent synchronous inits
  initTheme();
  initLockButton();
  initPasswordModal();
  initUnlockModal();
  initInvitation();
  initTextSync();
  initFileSearch();
  initFileUpload();
  initQR();
  initExport();
  initBeforeUnload();
  // CDN-loaded optional dependency: a failed network/SRI load must not abort
  // the rest of application initialization.
  initShortcuts(globalThis.hotkeys);
  initGestures();
  initSearch();
  initWriteAccess();
  initPresence();
  initPreview();
  initHistory();
  initOrganizer();
  initEditorUx();
  initRouter();
  const reconnectBtn = $('#reconnect-now');
  if (reconnectBtn) reconnectBtn.addEventListener('click', reconnectNow);

  // Async: load capabilities + identity in parallel
  await Promise.all([loadConvertCapabilitiesUI(), initIdentity()]);

  // Load pads, content, then connect WebSocket. A fresh install has no pads
  // (server-side Pad #1 seeding was removed): connecting would be closed with
  // 4404 "Pad not found", so stay deliberately offline until a pad exists —
  // switchPad() connects the moment the first one is created.
  await refreshPads();
  selectInitialPad();
  // Hash routing (R7): honor #/pad/<id> / #/trash before the default load so
  // a shared link lands directly on the right pad without a double load.
  const routed = applyRoute();
  if (!routed && state.currentPadId != null && state.pads.some((p) => p.id === state.currentPadId)) {
    await loadPadContent();
    connectWS();
  }
  if (
    'serviceWorker' in navigator &&
    (location.protocol === 'https:' || location.hostname === 'localhost' || location.hostname === '127.0.0.1')
  ) {
    navigator.serviceWorker.register('/sw.js').catch(() => {});
  }
}

init();
