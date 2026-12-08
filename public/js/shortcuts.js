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
import { hasOpenModal } from './modal-manager.js';
import { exportMarkdown } from './export.js';
import { openPadPreview } from './preview.js';
import { toggleSearch } from './search.js';
import { isReadOnly } from './write-access.js';
import { toggleOrganizer, isOrganizerOpen, closeOrganizer } from './organizer.js';
import { toggleSplitPreview, hideWikiAutocomplete } from './editor-ux.js';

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
  if (typeof hotkeysFn !== 'function') {
    console.warn('hotkeys-js not available; keyboard shortcuts disabled');
    return;
  }
  // Allow modifier-combo shortcuts inside <input> / <textarea>.
  hotkeysFn.filter = (event) => {
    const tag = event.target?.tagName;
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT') {
      return event.ctrlKey || event.metaKey || event.altKey;
    }
    return true;
  };

  // Ctrl/Cmd + N  →  New pad
  hotkeysFn('ctrl+n, command+n', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    if (isReadOnly()) { showToast('只读模式下无法新建手记', 'error'); return; }
    createPad();
  });

  // Ctrl/Cmd + S  →  Force-save current text (skip debounce)
  hotkeysFn('ctrl+s, command+s', async (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    if (state.currentPadId == null) return;
    if (isReadOnly()) { showToast('只读模式下无法保存', 'error'); return; }
    if (state.sendTimeout) {
      clearTimeout(state.sendTimeout);
      state.sendTimeout = null;
    }
    await sendTextNow();
    showToast('Saved', 'success');
  });

  // Ctrl/Cmd + E  →  Export as Markdown
  hotkeysFn('ctrl+e, command+e', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    exportMarkdown();
  });

  // Ctrl/Cmd + I  →  Toggle invite modal
  hotkeysFn('ctrl+i, command+i', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    toggleInviteModal();
  });

  // Ctrl/Cmd + L  →  Set / change password
  hotkeysFn('ctrl+l, command+l', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    if (isReadOnly()) { showToast('只读模式下无法设置口令', 'error'); return; }
    const pad = state.pads.find((p) => p.id === state.currentPadId);
    if (pad) showPasswordModal(pad.hasPassword ? 'change' : 'set');
  });

  // Ctrl/Cmd + U  →  Upload file (open file picker)
  hotkeysFn('ctrl+u, command+u', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    if (isReadOnly()) { showToast('只读模式下无法上传文件', 'error'); return; }
    $('#file-input')?.click();
  });

  // Ctrl/Cmd + F  →  Toggle file search
  hotkeysFn('ctrl+f, command+f', (e) => {
    if (document.activeElement === $('#text-input') || hasOpenModal()) return;
    e.preventDefault();
    toggleFileSearch();
  });

  // Ctrl/Cmd + Shift + F  →  Full-text pad search (FTS5)
  hotkeysFn('ctrl+shift+f, command+shift+f', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    toggleSearch();
  });

  // Ctrl/Cmd + Shift + P  →  Preview current pad body as Markdown
  hotkeysFn('ctrl+shift+p, command+shift+p', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    openPadPreview();
  });

  // Ctrl/Cmd + Shift + O  →  Toggle organizer drawer
  hotkeysFn('ctrl+shift+o, command+shift+o', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    toggleOrganizer();
  });

  // Ctrl/Cmd + Shift + V  →  Toggle desktop split preview
  hotkeysFn('ctrl+shift+v, command+shift+v', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    toggleSplitPreview();
  });

  document.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape') return;
    const ac = $('#wiki-autocomplete');
    if (ac && !ac.hidden) {
      hideWikiAutocomplete();
      return;
    }
    if (isOrganizerOpen() && !hasOpenModal()) {
      closeOrganizer();
    }
  });

  // Pad switching: Ctrl/Cmd + 1-9
  for (let i = 1; i <= 9; i++) {
    hotkeysFn(`ctrl+${i}, command+${i}`, (e) => {
      e.preventDefault();
      if (hasOpenModal()) return;
      if (i <= state.pads.length) {
        switchPad(state.pads[i - 1].id);
      }
    });
  }

  // Ctrl/Cmd + ,  →  Toggle theme
  hotkeysFn('ctrl+,, command+,', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
    $('#theme-toggle')?.click();
  });

  // Ctrl/Cmd + K  →  Show keyboard shortcuts help
  hotkeysFn('ctrl+k, command+k', (e) => {
    e.preventDefault();
    if (hasOpenModal()) return;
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
    [`${mod}+Shift+O`, '目录与标签'],
    [`${mod}+Shift+V`, '分栏实时预览'],
    [`${mod}+B`, '粗体'],
    [`${mod}+/`, '切换任务勾选'],
    ['Alt+↑/↓', '上下移动行'],
    [`${mod}+1-9`, '切换手记'],
    [`${mod}+,`, '切换主题'],
    [`${mod}+K`, '查看快捷键'],
    ['Esc', '关闭弹窗'],
  ];
  const frag = document.createDocumentFragment();
  shortcuts.forEach(([key, desc], idx) => {
    if (idx > 0) frag.appendChild(document.createElement('br'));
    const b = document.createElement('b');
    b.textContent = key;
    frag.append(b, document.createTextNode(`  ${desc}`));
  });
  const toast = $('#toast');
  toast.replaceChildren(frag);
  toast.className = 'toast shortcuts show';
  clearTimeout(state.toastTimer);
  state.toastTimer = setTimeout(() => {
    toast.classList.remove('show', 'shortcuts');
  }, 5000);
}
