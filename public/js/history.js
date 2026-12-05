/**
 * CoMark-Notepad — Revision history & trash UI
 *
 * Revision modal: snapshot list (metadata only) → click a row to preview the
 * full snapshot body → optional rollback. Trash modal: soft-deleted pads with
 * restore / purge. Both are on-demand fetches — nothing is cached in the
 * global state (core.js state shape stays untouched per AGENTS.md).
 */

import { state, $, showToast, escapeHtml, timeAgo, getPadSync, dropPadState } from './core.js';
import {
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

export function showRevisionModal(padId) {
  revisionPadId = padId;
  previewingRevision = null;
  $('#revision-preview').hidden = true;
  $('#revision-list').innerHTML = '<div class="revision-empty">加载中…</div>';
  openModal('revision-modal');
  loadRevisions(padId);
}

async function loadRevisions(padId) {
  try {
    const revisions = await listRevisionsApi(padId);
    // Guard against a pad switch while the request was in flight.
    if (padId !== revisionPadId) return;
    renderRevisions(revisions);
  } catch (e) {
    if (padId !== revisionPadId) return;
    $('#revision-list').innerHTML = `<div class="revision-empty">${escapeHtml(e.message)}</div>`;
  }
}

function renderRevisions(revisions) {
  const list = $('#revision-list');
  if (!Array.isArray(revisions) || revisions.length === 0) {
    list.innerHTML = '<div class="revision-empty">还没有历史快照</div>';
    return;
  }
  list.innerHTML = revisions
    .map(
      (r) => `
    <button type="button" class="revision-row" data-rid="${r.id}">
      <span class="revision-ver">v${r.textVersion}</span>
      <span class="revision-meta">${timeAgo(r.createdAt)} · ${escapeHtml(r.authorName || r.authorCode || '匿名')} · ${r.charCount} 字</span>
    </button>`
    )
    .join('');
  list.querySelectorAll('.revision-row').forEach((node) => {
    node.addEventListener('click', () => previewRevision(Number(node.dataset.rid)));
  });
}

async function previewRevision(revisionId) {
  const targetPadId = revisionPadId;
  try {
    const rev = await getRevisionApi(targetPadId, revisionId);
    if (targetPadId !== revisionPadId) return;
    previewingRevision = rev;
    $('#revision-preview-meta').textContent = `v${rev.textVersion} · ${timeAgo(rev.createdAt)} · ${rev.charCount} 字 · ${rev.authorName || rev.authorCode || '匿名'}`;
    // textContent, never innerHTML: snapshot bodies are user content.
    $('#revision-preview-text').textContent = rev.text;
    $('#revision-preview').hidden = false;
  } catch (e) {
    showToast(e.message, 'error');
  }
}

async function restoreToRevision() {
  if (!previewingRevision) return;
  const padId = revisionPadId;
  const rev = previewingRevision;
  // Rollback is a full-body overwrite: require the confirmed server version
  // as baseVersion (same concurrency contract as the text-write path).
  const baseVersion = getPadSync(padId).textVersion;
  showConfirmModal(
    `回滚到 v${rev.textVersion}？`,
    '当前内容会先自动保存为快照，回滚本身可以再次撤销。',
    '回滚',
    async () => {
      try {
        const result = await restoreRevisionApi(padId, rev.id, baseVersion);
        closeModal('revision-modal');
        // A rollback REPLACES the body: any pending local sync state (an
        // in-flight patch, a not-yet-sent target) would otherwise re-send the
        // pre-rollback content as a patch and resurrect it. The pre-rollback
        // body is already snapshotted server-side, so dropping the local
        // per-pad sync state and reloading is safe — and matches what the
        // user just asked for.
        dropPadState(padId);
        if (padId === state.currentPadId) await loadPadContent();
        showToast(`已回到版本 v${result.textVersion}，当前状态已存为快照`, 'success');
      } catch (e) {
        if (e.conflict) {
          // Someone edited meanwhile — resync the editor to the server state.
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
  $('#trash-list').innerHTML = '<div class="revision-empty">加载中…</div>';
  openModal('trash-modal');
  loadTrash();
}

async function loadTrash() {
  try {
    const items = await listTrashApi();
    renderTrash(items);
  } catch (e) {
    $('#trash-list').innerHTML = `<div class="revision-empty">${escapeHtml(e.message)}</div>`;
  }
}

function renderTrash(items) {
  const list = $('#trash-list');
  if (!Array.isArray(items) || items.length === 0) {
    list.innerHTML = '<div class="revision-empty">回收站是空的</div>';
    return;
  }
  list.innerHTML = items
    .map(
      (t) => `
    <div class="trash-row">
      <div class="trash-info">
        <span class="trash-id">${escapeHtml(t.title || `Pad #${t.id}`)}</span>
        <span class="revision-meta">${timeAgo(t.deletedAt)}删除 · ${t.charCount} 字 · ${Math.max(1, Math.ceil((t.expiresAt - Date.now()) / 86400000))}天后清除${t.hasPassword ? ' · 🔒' : ''}</span>
      </div>
      <div class="trash-actions">
        <button type="button" class="modal-btn confirm trash-restore" data-tid="${t.id}">恢复</button>
        <button type="button" class="modal-btn danger trash-purge" data-tid="${t.id}">彻底删除</button>
      </div>
    </div>`
    )
    .join('');
  list.querySelectorAll('.trash-restore').forEach((node) => {
    node.addEventListener('click', (e) =>
      withPending(e.currentTarget, () => restoreFromTrash(Number(node.dataset.tid)))
    );
  });
  list.querySelectorAll('.trash-purge').forEach((node) => {
    node.addEventListener('click', () => purgeFromTrash(Number(node.dataset.tid)));
  });
}

async function restoreFromTrash(padId) {
  try {
    await restoreTrashApi(padId);
    showToast(`Pad ${padId} 已恢复`, 'success');
    await refreshPads();
    loadTrash();
  } catch (e) {
    showToast(e.message, 'error');
    loadTrash();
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
        loadTrash();
      } catch (e) {
        showToast(e.message, 'error');
        loadTrash();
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
