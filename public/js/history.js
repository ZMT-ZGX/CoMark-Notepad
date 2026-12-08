/**
 * CoMark-Notepad — Revision history & trash UI
 *
 * Revision modal: snapshot list (metadata only) → click a row to preview the
 * full snapshot body → optional rollback. Trash modal: soft-deleted pads with
 * restore / purge. Both are on-demand fetches — nothing is cached in the
 * global state (core.js state shape stays untouched per AGENTS.md).
 */

import { state, $, showToast, timeAgo, getPadSync, dropPadState } from './core.js';
import {
  fetchPadContent,
  listRevisionsApi,
  getRevisionApi,
  restoreRevisionApi,
  listTrashApi,
  restoreTrashApi,
  purgeTrashApi,
} from './server.js';
import { openModal, closeModal, withPending } from './modal-manager.js';
import { loadPadContent, refreshPads } from './pads.js';
import { showConfirmModal } from './modals.js';

// ── Revision history ─────────────────────────────────────────────────

let revisionPadId = null;
let previewingRevision = null;
let revListSeq = 0;
let revPreviewSeq = 0;
let trashSeq = 0;

function createEmptyNote(text) {
  const el = document.createElement('div');
  el.className = 'revision-empty';
  el.textContent = text;
  return el;
}

export function showRevisionModal(padId) {
  revisionPadId = padId;
  previewingRevision = null;
  $('#revision-preview').hidden = true;
  $('#revision-list').replaceChildren(createEmptyNote('加载中…'));
  openModal('revision-modal');
  void loadRevisions(padId);
}

async function loadRevisions(padId) {
  const seq = ++revListSeq;
  try {
    const revisions = await listRevisionsApi(padId);
    if (seq !== revListSeq || padId !== revisionPadId) return;
    renderRevisions(revisions);
  } catch (e) {
    if (seq !== revListSeq || padId !== revisionPadId) return;
    $('#revision-list').replaceChildren(createEmptyNote(e.message));
  }
}

function renderRevisions(revisions) {
  const list = $('#revision-list');
  if (!Array.isArray(revisions) || revisions.length === 0) {
    list.replaceChildren(createEmptyNote('还没有历史快照'));
    return;
  }
  const nodes = revisions.map((r) => {
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'revision-row';
    btn.dataset.rid = String(r.id);
    const ver = document.createElement('span');
    ver.className = 'revision-ver';
    ver.textContent = `v${r.textVersion}`;
    const meta = document.createElement('span');
    meta.className = 'revision-meta';
    meta.textContent = `${timeAgo(r.createdAt)} · ${r.authorName || r.authorCode || '匿名'} · ${r.charCount} 字`;
    btn.append(ver, meta);
    btn.addEventListener('click', () => previewRevision(Number(r.id)));
    return btn;
  });
  list.replaceChildren(...nodes);
}

async function previewRevision(revisionId) {
  const targetPadId = revisionPadId;
  const seq = ++revPreviewSeq;
  try {
    const rev = await getRevisionApi(targetPadId, revisionId);
    if (seq !== revPreviewSeq || targetPadId !== revisionPadId) return;
    previewingRevision = rev;
    $('#revision-preview-meta').textContent = `v${rev.textVersion} · ${timeAgo(rev.createdAt)} · ${rev.charCount} 字 · ${rev.authorName || rev.authorCode || '匿名'}`;
    $('#revision-preview-text').textContent = rev.text;
    $('#revision-preview').hidden = false;
  } catch (e) {
    if (seq === revPreviewSeq) showToast(e.message, 'error');
  }
}

async function resolveCurrentVersion(padId) {
  if (padId === state.currentPadId) return getPadSync(padId).textVersion;
  try {
    const res = await fetchPadContent(padId);
    if (res.ok) {
      const data = await res.json();
      if (Number.isInteger(data.textVersion)) return data.textVersion;
    }
  } catch {}
  return getPadSync(padId).textVersion;
}

async function restoreToRevision() {
  if (!previewingRevision) return;
  const padId = revisionPadId;
  const rev = previewingRevision;
  const baseVersion = await resolveCurrentVersion(padId);
  showConfirmModal(
    `回滚到 v${rev.textVersion}？`,
    '当前内容会先自动保存为快照，回滚本身可以再次撤销。',
    '回滚',
    async () => {
      try {
        const result = await restoreRevisionApi(padId, rev.id, baseVersion);
        closeModal('revision-modal');
        dropPadState(padId);
        if (padId === state.currentPadId) await loadPadContent();
        showToast(`已回到版本 v${result.textVersion}，当前状态已存为快照`, 'success');
      } catch (e) {
        if (e.conflict) {
          closeModal('revision-modal');
          if (padId === state.currentPadId) await loadPadContent();
          showToast('内容已被他人更新，请刷新后再试', 'error');
        } else {
          showToast(e.message, 'error');
        }
      }
    }
  );
}

// ── Trash ────────────────────────────────────────────────────────────

export function showTrashModal() {
  $('#trash-list').replaceChildren(createEmptyNote('加载中…'));
  openModal('trash-modal');
  void loadTrash();
}

async function loadTrash() {
  const seq = ++trashSeq;
  try {
    const items = await listTrashApi();
    if (seq !== trashSeq) return;
    renderTrash(items);
  } catch (e) {
    if (seq !== trashSeq) return;
    $('#trash-list').replaceChildren(createEmptyNote(e.message));
  }
}

function renderTrash(items) {
  const list = $('#trash-list');
  if (!Array.isArray(items) || items.length === 0) {
    list.replaceChildren(createEmptyNote('回收站是空的'));
    return;
  }
  const nodes = items.map((t) => {
    const row = document.createElement('div');
    row.className = 'trash-row';

    const info = document.createElement('div');
    info.className = 'trash-info';
    const idEl = document.createElement('span');
    idEl.className = 'trash-id';
    idEl.textContent = t.title || `Pad #${t.id}`;
    const meta = document.createElement('span');
    meta.className = 'revision-meta';
    const daysLeft = Math.max(1, Math.ceil((t.expiresAt - Date.now()) / 86400000));
    meta.textContent = `${timeAgo(t.deletedAt)}删除 · ${t.charCount} 字 · ${daysLeft}天后清除${t.hasPassword ? ' · 🔒' : ''}`;
    info.append(idEl, meta);

    const actions = document.createElement('div');
    actions.className = 'trash-actions';
    const restoreBtn = document.createElement('button');
    restoreBtn.type = 'button';
    restoreBtn.className = 'modal-btn confirm trash-restore';
    restoreBtn.dataset.tid = String(t.id);
    restoreBtn.textContent = '恢复';
    restoreBtn.addEventListener('click', (e) => withPending(e.currentTarget, () => restoreFromTrash(Number(t.id))));

    const purgeBtn = document.createElement('button');
    purgeBtn.type = 'button';
    purgeBtn.className = 'modal-btn danger trash-purge';
    purgeBtn.dataset.tid = String(t.id);
    purgeBtn.textContent = '彻底删除';
    purgeBtn.addEventListener('click', () => purgeFromTrash(Number(t.id)));
    actions.append(restoreBtn, purgeBtn);

    row.append(info, actions);
    return row;
  });
  list.replaceChildren(...nodes);
}

async function restoreFromTrash(padId) {
  try {
    await restoreTrashApi(padId);
    showToast(`Pad ${padId} 已恢复`, 'success');
    await refreshPads();
    await loadTrash();
  } catch (e) {
    showToast(e.message, 'error');
    await loadTrash();
  }
}

function purgeFromTrash(padId) {
  showConfirmModal(
    `彻底删除 Pad ${padId}？`,
    '此操作不可恢复：正文、附件与全部历史快照都会被永久清除。',
    '彻底删除',
    async () => {
      try {
        await purgeTrashApi(padId);
        showToast(`Pad ${padId} 已彻底删除`);
        await loadTrash();
      } catch (e) {
        showToast(e.message, 'error');
        await loadTrash();
      }
    }
  );
}

// ── Init ─────────────────────────────────────────────────────────────

export function initHistory() {
  const trashBtn = $('#trash-btn');
  if (trashBtn) trashBtn.addEventListener('click', showTrashModal);
  const closeRev = $('#revision-close');
  if (closeRev) closeRev.addEventListener('click', () => closeModal('revision-modal'));
  const closeTrash = $('#trash-close');
  if (closeTrash) closeTrash.addEventListener('click', () => closeModal('trash-modal'));
  const restoreBtn = $('#revision-restore-btn');
  if (restoreBtn) restoreBtn.addEventListener('click', (e) => withPending(e.currentTarget, restoreToRevision));
}
