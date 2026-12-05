/**
 * Keyboard shortcuts module — powered by hotkeys-js.
 *
 * All shortcuts use Ctrl (Windows/Linux) or ⌘ (macOS) modifiers so they
 * don't conflict with normal typing in the textarea.
 */

import { state, $, showToast } from './core.js';
import { createPad, switchPad } from './pads.js';
import { showPasswordModal } from './modals.js';
import { toggleInviteModal } from './invitation.js';
import { sendTextNow } from './text-sync.js';
import { closeAllModals } from './modal-manager.js';
import { exportMarkdown } from './export.js';
import { openPadPreview } from './preview.js';
import { toggleSearch } from './search.js';

/* global hotkeys */

/**
 * @typedef {typeof hotkeys} HotkeysFn
 */

/**
 * Focus the textarea and place cursor at the end.
 */
function focusEditor() {
  const ta = $('#text-input');
  ta.focus();
  ta.setSelectionRange(ta.value.length, ta.value.length);
}

/**
 * Toggle the file-search input.
 */
function toggleFileSearch() {
  const bar = $('#file-search-bar');
  if (!bar) return;
  bar.hidden = !bar.hidden;
  bar.dataset.manualOpen = bar.hidden ? '0' : '1';
  if (!bar.hidden) {
    const input = $('#file-search');
    if (input) input.focus();
  }
}

/**
 * Register all keyboard shortcuts.
 * @param {HotkeysFn} hotkeysFn
 */
export function initShortcuts(hotkeysFn) {
  // The hotkeys-js global is loaded from a CDN <script>. If it failed to load
  // (e.g. blocked by CSP), skip silently instead of throwing and aborting the
  // whole app init chain.
  if (typeof hotkeysFn !== 'function') {
    console.warn('hotkeys-js not available; keyboard shortcuts disabled');
    return;
  }
  // Allow hotkeys to fire even when focus is inside <input> / <textarea>.
  // This is essential for Ctrl+S (save), Ctrl+E (export), etc.
  hotkeysFn.filter = (event) => {
    const tag = event.target?.tagName;
    // Always allow processing — individual handlers decide what to do.
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') {
      // Allow modifier-combo shortcuts AND Escape inside text fields.
      return event.ctrlKey || event.metaKey || event.altKey || event.key === 'Escape';
    }
    return true;
  };

  // ── Pad management ──────────────────────────────────────────────

  // Ctrl/Cmd + N  →  New pad
  hotkeysFn('ctrl+n, command+n', (e) => {
    e.preventDefault();
    createPad();
  });

  // Ctrl/Cmd + S  →  Force-save current text (skip debounce)
  hotkeysFn('ctrl+s, command+s', (e) => {
    e.preventDefault();
    if (state.sendTimeout) {
      clearTimeout(state.sendTimeout);
      state.sendTimeout = null;
    }
    sendTextNow();
    showToast('Saved', 'success');
  });

  // Ctrl/Cmd + E  →  Export as Markdown
  hotkeysFn('ctrl+e, command+e', (e) => {
    e.preventDefault();
    exportMarkdown();
  });

  // ── Modal shortcuts ─────────────────────────────────────────────

  // Ctrl/Cmd + I  →  Toggle invite modal
  hotkeysFn('ctrl+i, command+i', (e) => {
    e.preventDefault();
    toggleInviteModal();
  });

  // Ctrl/Cmd + L  →  Set / change password
  hotkeysFn('ctrl+l, command+l', (e) => {
    e.preventDefault();
    const pad = state.pads.find((p) => p.id === state.currentPadId);
    if (pad) showPasswordModal(pad.hasPassword ? 'change' : 'set');
  });

  // Escape  →  Close all modals
  hotkeysFn('escape', (e) => {
    e.preventDefault();
    closeAllModals();
  });

  // ── File shortcuts ──────────────────────────────────────────────

  // Ctrl/Cmd + U  →  Upload file (open file picker)
  hotkeysFn('ctrl+u, command+u', (e) => {
    e.preventDefault();
    $('#file-input')?.click();
  });

  // Ctrl/Cmd + F  →  Toggle file search
  hotkeysFn('ctrl+f, command+f', (e) => {
    // Only intercept when the file section is visible (not in textarea).
    if (document.activeElement === $('#text-input')) return;
    e.preventDefault();
    toggleFileSearch();
  });

  // Ctrl/Cmd + Shift + F  →  Full-text pad search (FTS5)
  hotkeysFn('ctrl+shift+f, command+shift+f', (e) => {
    e.preventDefault();
    toggleSearch();
  });

  // Ctrl/Cmd + Shift + P  →  Preview current pad body as Markdown
  hotkeysFn('ctrl+shift+p, command+shift+p', (e) => {
    e.preventDefault();
    openPadPreview();
  });

  // ── Pad switching: Ctrl/Cmd + 1-9 ──────────────────────────────

  for (let i = 1; i <= 9; i++) {
    hotkeysFn(`ctrl+${i}, command+${i}`, (e) => {
      e.preventDefault();
      if (i <= state.pads.length) {
        switchPad(state.pads[i - 1].id);
      }
    });
  }

  // ── Misc ────────────────────────────────────────────────────────

  // Ctrl/Cmd + ,  →  Toggle theme
  hotkeysFn('ctrl+,, command+,', (e) => {
    e.preventDefault();
    $('#theme-toggle')?.click();
  });

  // Ctrl/Cmd + K  →  Show keyboard shortcuts help
  hotkeysFn('ctrl+k, command+k', (e) => {
    e.preventDefault();
    showShortcutsHelp();
  });
}

/**
 * Display a toast listing all available shortcuts.
 */
function showShortcutsHelp() {
  const mod = navigator.platform?.includes('Mac') ? '⌘' : 'Ctrl';
  const shortcuts = [
    [`${mod}+N`, '新建手记'],
    [`${mod}+S`, '立即同步'],
    [`${mod}+E`, '导出 Markdown'],
    [`${mod}+I`, '邀请'],
    [`${mod}+L`, '设置口令'],
    [`${mod}+U`, '上传文件'],
    [`${mod}+F`, '搜索文件'],
    [`${mod}+Shift+F`, '全文搜索'],
    [`${mod}+Shift+P`, '预览正文'],
    [`${mod}+1-9`, '切换手记'],
    [`${mod}+,`, '切换主题'],
    [`${mod}+K`, '查看快捷键'],
    ['Esc', '关闭弹窗'],
  ];
  const html = shortcuts
    .map(([key, desc]) => `<b>${key}</b>  ${desc}`)
    .join('<br>');
  const toast = $('#toast');
  toast.innerHTML = html;
  toast.classList.add('shortcuts');
  toast.classList.add('show');
  clearTimeout(state.toastTimer);
  state.toastTimer = setTimeout(() => {
    toast.classList.remove('show');
    toast.classList.remove('shortcuts');
  }, 5000);
}
