/**
 * Mobile touch-gesture module — passive native touch swipe detection.
 *
 * Only initialised on mobile viewports (`.is-mobile` on <html>).
 * Provides:
 *   - Swipe Left / Right on the main area → switch Pad
 *   - Swipe Down on the main area → close open modals
 */

import { state, showToast } from './core.js';
import { switchPad } from './pads.js';
import { closeAllModals, hasOpenModal } from './modal-manager.js';

const SWIPE_MIN_PX = 60;
const SWIPE_MAX_MS = 350;

function navigatePad(direction) {
  const pads = state.pads;
  if (pads.length <= 1) return;

  const idx = pads.findIndex((p) => p.id === state.currentPadId);
  const nextIdx = direction === 'left'
    ? (idx + 1) % pads.length
    : (idx - 1 + pads.length) % pads.length;

  const target = pads[nextIdx];
  switchPad(target.id);
  showToast(`Pad ${target.id}`);
}

let detachListeners = null;

export function initGestures() {
  const isMobile = document.documentElement.classList.contains('is-mobile');
  if (!isMobile) {
    reinitGesturesTeardown();
    return;
  }

  const main = document.querySelector('main');
  if (!main || detachListeners) return;

  let startX = 0;
  let startY = 0;
  let startTime = 0;
  let startTarget = null;
  let tracking = false;

  const onTouchStart = (e) => {
    if (e.touches.length !== 1) {
      tracking = false;
      return;
    }
    const t = e.touches[0];
    startX = t.clientX;
    startY = t.clientY;
    startTime = Date.now();
    startTarget = e.target instanceof Element ? e.target : null;
    tracking = true;
  };

  const onTouchCancel = () => { tracking = false; };

  const onTouchEnd = (e) => {
    if (!tracking) return;
    tracking = false;
    const t = e.changedTouches[0];
    if (!t || Date.now() - startTime > SWIPE_MAX_MS) return;
    const dx = t.clientX - startX;
    const dy = t.clientY - startY;

    if (hasOpenModal()) {
      if (dy > SWIPE_MIN_PX && Math.abs(dy) > Math.abs(dx) * 1.5) closeAllModals();
      return;
    }

    if (startTarget && startTarget.closest('#text-input')) return;
    if (Math.abs(dx) >= SWIPE_MIN_PX && Math.abs(dx) > Math.abs(dy) * 1.5) {
      navigatePad(dx < 0 ? 'left' : 'right');
    }
  };

  main.addEventListener('touchstart', onTouchStart, { passive: true });
  main.addEventListener('touchend', onTouchEnd, { passive: true });
  main.addEventListener('touchcancel', onTouchCancel, { passive: true });

  detachListeners = () => {
    main.removeEventListener('touchstart', onTouchStart);
    main.removeEventListener('touchend', onTouchEnd);
    main.removeEventListener('touchcancel', onTouchCancel);
    detachListeners = null;
  };
}

function reinitGesturesTeardown() {
  if (detachListeners) detachListeners();
}

export function reinitGesturesOnResize() {
  reinitGesturesTeardown();
  initGestures();
}
