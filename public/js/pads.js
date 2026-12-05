import { state, $, showToast, getPadToken, setPadToken, findPad, getFilesForPad, dropPadState } from './core.js';
import { fetchState, fetchPadContent, createPadApi, deletePadApi, renamePadApi } from './server.js';
import { renderFilesList, updateTextStats } from './files.js';
import { connectWS } from './ws.js';
import { showUnlockModal, showConfirmModal } from './modals.js';
import { syncHashForPad } from './router.js';
import { showRevisionModal } from './history.js';
import { openModal, closeModal, withPending } from './modal-manager.js';
import { isReadOnly } from './write-access.js';

const PAGE_TITLE = document.title;

// Keep this in step with src/utils/padTitle.ts.
function derivePadTitle(text) {
  for (const rawLine of text.slice(0, 400).split('\n')) {
    if (/^\s*!\[[^\]]*\]\([^)]*\)\s*$/.test(rawLine)) continue;
    const line = rawLine.replace(/\*\*|__|`/g, '')
      .replace(/^[\s>#]+/, '')
      .replace(/^(?:[-*+]|\d+[.)])\s+/, '')
      .replace(/(?<!!)\[([^\]]+)\]\([^)]*\)/g, '$1')
      .replace(/\s+/g, ' ').replace(/^[\s*~_]+|[\s*~_]+$/g, '').trim();
    if (!line) continue;
    const chars = Array.from(line);
    return chars.length > 30 ? `${chars.slice(0, 30).join('')}…` : line;
  }
  return null;
}

function writeTabLabel(btn, pad, title) {
  btn.textContent = title || pad.id;
  btn.title = `${title || `手记 ${pad.id}`}${pad.hasPassword ? '（已上锁）' : ''}`;
}

export function updateCurrentPadTitle(text, padId = state.currentPadId) {
  if (padId !== state.currentPadId) return;
  const pad = findPad(padId);
  if (!pad || (pad.hasPassword && !getPadToken(padId))) return;
  const title = pad.explicitTitle || derivePadTitle(text);
  pad.title = title;
  const btn = $(`[data-testid="pad-tab-${padId}"]`);
  if (btn) writeTabLabel(btn, pad, title);
  document.title = title ? `${title} · ${PAGE_TITLE}` : PAGE_TITLE;
}

function showRenameModal(padId) {
  const pad = findPad(padId);
  if (!pad) return;
  if (isReadOnly()) return showToast('只读模式下无法重命名', 'error');
  const modal = $('#pad-rename-modal');
  const input = $('#pad-rename-input');
  const error = $('#pad-rename-error');
  const submit = $('#pad-rename-submit');
  input.value = pad.explicitTitle || '';
  error.hidden = true;
  $('#pad-rename-cancel').onclick = () => closeModal(modal);
  $('#pad-rename-form').onsubmit = (event) => {
    event.preventDefault();
    withPending(submit, async () => {
      error.hidden = true;
      try {
        await renamePadApi(padId, input.value);
        closeModal(modal);
        await refreshPads();
      } catch (err) {
        error.textContent = err.message;
        error.hidden = false;
      }
    });
  };
  openModal(modal);
  input.focus();
  input.select();
}

// --- Pad Tabs ---

export function renderPadTabs() {
  const container = $('#pad-tabs');
  container.innerHTML = '';

  function addPadBtn(pad) {
    const btn = document.createElement('button');
    btn.className = 'pad-btn' + (pad.id === state.currentPadId ? ' active' : '');
    btn.dataset.testid = `pad-tab-${pad.id}`;
    btn.dataset.padId = String(pad.id);
    btn.setAttribute('aria-current', pad.id === state.currentPadId ? 'true' : 'false');
    if (pad.hasPassword) btn.classList.add('locked');
    writeTabLabel(btn, pad, pad.title);
    btn.addEventListener('dblclick', () => showRenameModal(pad.id));
    btn.addEventListener('click', () => {
      if (state.longPressed) { state.longPressed = false; return; }
      switchPad(pad.id);
    });
    btn.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      showPadContextMenu(pad.id, e.clientX, e.clientY);
    });
    // Long-press for mobile (no right-click)
    let longPressTimer;
    btn.addEventListener('touchstart', () => {
      state.longPressed = false;
      longPressTimer = setTimeout(() => {
        state.longPressed = true;
        const rect = btn.getBoundingClientRect();
        showPadContextMenu(pad.id, rect.left, rect.bottom);
      }, 600);
    }, { passive: true });
    btn.addEventListener('touchend', () => {
      clearTimeout(longPressTimer);
      if (state.longPressed) {
        setTimeout(() => { state.longPressed = false; }, 400);
      }
    });
    btn.addEventListener('touchmove', () => {
      clearTimeout(longPressTimer);
      state.longPressed = false;
    });
    btn.addEventListener('touchcancel', () => {
      clearTimeout(longPressTimer);
      state.longPressed = false;
    });
    container.appendChild(btn);
  }

  for (const pad of state.pads) {
    addPadBtn(pad);
  }

  const active = findPad(state.currentPadId);
  document.title = active?.title ? `${active.title} · ${PAGE_TITLE}` : PAGE_TITLE;

  // Add [+] button
  const addBtn = document.createElement('button');
  addBtn.className = 'pad-add-btn';
  addBtn.dataset.testid = 'new-pad';
  addBtn.innerHTML = '<svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><line x1="12" y1="5" x2="12" y2="19"/><line x1="5" y1="12" x2="19" y2="12"/></svg>';
  addBtn.title = '新建手记';
  addBtn.addEventListener('click', createPad);
  container.appendChild(addBtn);
}

export async function switchPad(padId) {
  if (padId === state.currentPadId) return;
  $('#text-input').blur();
  // Persist the OLD pad's in-flight op / pending edits into its offline queue
  // BEFORE touching shared connection state, so they can't be lost or leak
  // into the new pad (P1 #3). The per-pad sync map keeps the old pad's shadow
  // isolated, so returning to it later resumes cleanly.
  if (state.sendTimeout) {
    clearTimeout(state.sendTimeout);
    const { sendTextNow } = await import('./text-sync.js');
    await sendTextNow(state.currentPadId);
  }
  const { requeueInflight, cancelPendingImagePastes, setEditorText } = await import('./text-sync.js');
  requeueInflight(state.currentPadId);
  cancelPendingImagePastes();

  state.currentPadId = padId;
  setEditorText($('#text-input'), '');
  updateTextStats();

  renderPadTabs();
  updateLockButton();
  renderFilesList(getFilesForPad(padId));

  await loadPadContent();
  connectWS();
  // URL reflects the pad (R7): pushes a history entry on user-initiated
  // switches; the back/forward-driven path is a no-op here (hash matches).
  syncHashForPad(padId);
}

export async function createPad() {
  try {
    const data = await createPadApi();
    const newPad = {
      id: data.id,
      hasPassword: data.hasPassword || false,
      createdAt: Date.now(),
      ownerUserId: data.ownerUserId || null,
      title: null,
      explicitTitle: null,
    };
    state.pads.push(newPad);
    renderPadTabs();
    await switchPad(data.id);
    showToast(`Created pad ${data.id}`, 'success');
  } catch (e) {
    showToast(e.message, 'error');
  }
}

export async function refreshPads() {
  try {
    const data = await fetchState();
    if (!Array.isArray(data.pads)) throw new Error('Invalid pads data');
    state.pads = data.pads;
    state.allFiles = Array.isArray(data.files) ? data.files : [];
    renderFilesList(getFilesForPad(state.currentPadId));
    renderPadTabs();
    updateLockButton();
  } catch (e) {
    console.warn('Failed to refresh pads:', e);
    showPadsRetry();
  }
}

function showPadsRetry() {
  const container = $('#pad-tabs');
  if (!container || container.querySelector('.pad-retry-btn')) return;
  const btn = document.createElement('button');
  btn.className = 'pad-retry-btn';
  btn.type = 'button';
  btn.textContent = '加载失败，点击重试';
  btn.addEventListener('click', async () => {
    btn.disabled = true;
    btn.textContent = '重试中…';
    try {
      await refreshPads();
      await loadPadContent();
    } finally {
      btn.disabled = false;
      btn.textContent = '加载失败，点击重试';
    }
  });
  container.appendChild(btn);
}

export async function loadPadContent() {
  const padId = state.currentPadId;
  try {
    const res = await fetchPadContent(padId);
    if (padId !== state.currentPadId) return;

    if (res.status === 403) {
      const data = await res.json();
      if (data.hasPassword) {
        showUnlockModal(padId);
        return;
      }
    }
    if (!res.ok) throw new Error('Failed to load pad');
    const data = await res.json();
    if (padId !== state.currentPadId) return;
    const nextVersion = Number.isInteger(data.textVersion) ? data.textVersion : 0;
    // Import text-sync lazily to avoid circular dep at init time
    const { applyLoadedText } = await import('./text-sync.js');
    applyLoadedText(data.text || '', nextVersion, padId);
  } catch (e) {
    console.warn('Failed to load pad content:', e);
    showToast('内容加载失败，请重试', 'error');
  }
}

// --- Lock Button ---

export function updateLockButton() {
  const pad = findPad(state.currentPadId);
  const btn = $('#pad-lock-btn');
  if (!pad) { btn.hidden = true; return; }
  btn.hidden = false;
  if (pad.hasPassword) {
    btn.title = 'Change/remove password';
    btn.style.color = 'var(--primary)';
  } else {
    btn.title = 'Set password';
    btn.style.color = '';
  }
}

export function initLockButton() {
  $('#pad-lock-btn').addEventListener('click', async () => {
    const { showPasswordModal } = await import('./modals.js');
    const pad = findPad(state.currentPadId);
    if (!pad) return;
    showPasswordModal(pad.hasPassword ? 'change' : 'set');
  });
}

// --- Pad context menu (history / trash) ---

let contextMenuEl = null;
let contextMenuDismiss = null;

function closePadContextMenu() {
  if (contextMenuEl) {
    contextMenuEl.remove();
    contextMenuEl = null;
    document.removeEventListener('click', contextMenuDismiss, true);
    document.removeEventListener('keydown', contextMenuDismiss, true);
    document.removeEventListener('scroll', contextMenuDismiss, true);
    window.removeEventListener('resize', contextMenuDismiss);
    contextMenuDismiss = null;
  }
}

function showPadContextMenu(padId, x, y) {
  closePadContextMenu();
  contextMenuEl = document.createElement('div');
  contextMenuEl.className = 'pad-context-menu';
  contextMenuEl.innerHTML = `
    <button type="button" class="pad-context-item" data-action="rename">重命名</button>
    <button type="button" class="pad-context-item" data-action="history">历史版本</button>
    <button type="button" class="pad-context-item pad-context-danger" data-action="trash">移到回收站</button>`;
  document.body.appendChild(contextMenuEl);
  // Keep the menu inside the viewport.
  const menuRect = contextMenuEl.getBoundingClientRect();
  const left = Math.min(x, window.innerWidth - menuRect.width - 8);
  const top = Math.min(y, window.innerHeight - menuRect.height - 8);
  contextMenuEl.style.left = `${Math.max(4, left)}px`;
  contextMenuEl.style.top = `${Math.max(4, top)}px`;

  contextMenuEl.addEventListener('click', (e) => {
    const item = e.target.closest('.pad-context-item');
    if (!item) return;
    const action = item.dataset.action;
    closePadContextMenu();
    if (action === 'rename') showRenameModal(padId);
    else if (action === 'history') showRevisionModal(padId);
    else if (action === 'trash') showTrashPadConfirm(padId);
  });
  // Dismiss on any outside click / Esc / scroll / resize; capture phase so it
  // wins over other handlers. One dismiss closure removes all of its listeners.
  contextMenuDismiss = (e) => {
    if (e.type === 'keydown' && e.key !== 'Escape') return;
    if (e.type === 'click' && contextMenuEl && contextMenuEl.contains(e.target)) return;
    closePadContextMenu();
  };
  setTimeout(() => {
    if (!contextMenuEl) return;
    document.addEventListener('click', contextMenuDismiss, true);
    document.addEventListener('keydown', contextMenuDismiss, true);
    document.addEventListener('scroll', contextMenuDismiss, true);
    window.addEventListener('resize', contextMenuDismiss);
  });
}

// --- Trash Pad (soft delete) ---

async function showTrashPadConfirm(padId) {
  showConfirmModal(
    `把 Pad ${padId} 移到回收站？`,
    '删除后可在回收站中恢复；超过保留期才会被彻底清除。',
    '移到回收站',
    async () => {
      try {
        await deletePadApi(padId);
        setPadToken(padId, null);
        dropPadState(padId);
        if (padId === state.currentPadId) {
          const nextPad = state.pads
            .filter(p => p.id !== padId)
            .sort((a, b) => a.createdAt - b.createdAt)[0];
          if (nextPad) {
            await switchPad(nextPad.id);
          } else {
            const { cancelPendingImagePastes, setEditorText } = await import('./text-sync.js');
            cancelPendingImagePastes();
            setEditorText($('#text-input'), '');
            updateTextStats();
            state.currentPadId = null;
            history.replaceState(null, '', location.pathname + location.search);
          }
        }
        await refreshPads();
        showToast(`Pad ${padId} 已移到回收站`);
      } catch (e) {
        showToast(e.message);
      }
    }
  );
}
