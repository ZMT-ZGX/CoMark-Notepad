import {
  state, $, showToast, getPadToken, padAuthHeaders, upsertLocalFile, removeLocalFile,
  formatSize, timeAgo, fileIcon, isConvertible, MAX_FILE_SIZE,
} from './core.js';
import { deleteFileApi, convertFileApi, uploadWithProgress } from './server.js';
import { openModal, closeModal } from './modal-manager.js';

// --- Text Stats (Memos / SiYuan style) ---

const textarea = () => $('#text-input');

// CJK counted per character, Latin counted per word — the convention used by
// Memos / SiYuan / VSCode, so "字数" matches what a Chinese writer expects
// for a mixed-language document. Reading speed is weighted separately
// (400 字/min CJK vs 200 wpm Latin) so the estimate stays sane per language.
const CJK_RE = /[\u3400-\u4dbf\u4e00-\u9fff\u3040-\u30ff\uac00-\ud7af]/g;
const LATIN_RE = /[A-Za-z0-9_'-]+/g;

function countText(text) {
  const cjk = (text.match(CJK_RE) || []).length;
  const latin = (text.match(LATIN_RE) || []).length;
  return {
    words: cjk + latin,
    minutes: Math.round(cjk / 400 + latin / 200),
  };
}

export function updateTextStats() {
  const stats = $('#text-stats');
  if (!stats) return;
  const ta = textarea();
  const text = ta.value;
  const { words, minutes } = countText(text);
  const lines = text ? text.split('\n').length : 1;

  let out = words
    ? `${words.toLocaleString()} 字 · ${lines.toLocaleString()} 行 · 约 ${Math.max(1, minutes)} 分钟`
    : `0 字 · ${lines.toLocaleString()} 行`;

  // Selection-aware: show the selected span so a writer can measure a passage.
  const start = ta.selectionStart;
  const end = ta.selectionEnd;
  if (end > start) {
    const sel = countText(text.slice(start, end)).words;
    out = `选中 ${sel.toLocaleString()} 字 / 共 ${out}`;
  }
  stats.textContent = out;
}

// Per-keystroke updates are debounced: the regex scan is O(n) and the old
// code ran it on every `input` event. Remote patches / pastes call
// updateTextStats() directly, so they stay immediate.
let statsTimer = null;
export function scheduleTextStats() {
  if (statsTimer) return;
  statsTimer = setTimeout(() => {
    statsTimer = null;
    updateTextStats();
  }, 200);
}

const CONVERT_DOC = '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8z"/><polyline points="14 2 14 8 20 8"/><line x1="16" y1="13" x2="8" y2="13"/><line x1="16" y1="17" x2="8" y2="17"/>';
const CONVERT_SPIN = '<path d="M12 2v4M12 18v4M4.93 4.93l2.83 2.83M16.24 16.24l2.83 2.83M2 12h4M18 12h4M4.93 19.07l2.83-2.83M16.24 7.76l2.83-2.83"/>';
const CONVERT_CHECK = '<polyline points="20 6 9 17 4 12"/>';
const DOWNLOAD_SVG = '<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" y1="15" x2="12" y2="3"/>';
const DELETE_SVG = '<polyline points="3 6 5 6 21 6"/><path d="M19 6v14a2 2 0 0 1-2 2H7a2 2 0 0 1-2-2V6m3 0V4a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2v2"/>';

function svgIcon(markup, className, strokeWidth = '2') {
  const parsed = new DOMParser().parseFromString(
    `<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="${strokeWidth}">${markup}</svg>`,
    'image/svg+xml',
  );
  const svg = document.importNode(parsed.documentElement, true);
  if (className) svg.setAttribute('class', className);
  return svg;
}

function fileActionButton(kind, title, icons) {
  const btn = document.createElement('button');
  btn.className = `file-action ${kind}`;
  btn.title = title;
  btn.append(...icons);
  return btn;
}

function fileIconNode(name) {
  const icon = document.createElement('div');
  icon.className = 'file-icon';
  icon.textContent = fileIcon(name);
  return icon;
}

function fileInfoNode(file, sizeLabel, isMd) {
  const info = document.createElement('div');
  info.className = 'file-info';
  const name = document.createElement('div');
  name.className = isMd ? 'file-name is-previewable' : 'file-name';
  if (isMd) name.title = '点击预览';
  name.textContent = file.originalName;
  const meta = document.createElement('div');
  meta.className = 'file-meta';
  meta.dataset.size = sizeLabel;
  meta.textContent = `${sizeLabel} · ${timeAgo(file.createdAt)}`;
  info.append(name, meta);
  return info;
}

function fileActionsNode(showConvert) {
  const actions = document.createElement('div');
  actions.className = 'file-actions';
  if (showConvert) {
    actions.append(fileActionButton('convert', '转为 Markdown', [
      svgIcon(CONVERT_DOC, 'icon-doc'),
      svgIcon(CONVERT_SPIN, 'icon-spinner'),
      svgIcon(CONVERT_CHECK, 'icon-check', '2.5'),
    ]));
  }
  actions.append(
    fileActionButton('download', '下载', [svgIcon(DOWNLOAD_SVG)]),
    fileActionButton('delete', '删除', [svgIcon(DELETE_SVG)]),
  );
  return actions;
}

// --- File Element Creation ---

function createFileElement(file) {
  const el = document.createElement('div');
  el.className = 'file-item';
  el.dataset.id = file.id;
  el.dataset.createdAt = String(file.createdAt || Date.now());

  const sizeLabel = formatSize(file.size);
  const showConvert = isConvertible(file.originalName) && file.size <= state.convertCapabilities.maxBytes;
  const isMd = (file.originalName || '').toLowerCase().endsWith('.md');
  el.append(fileIconNode(file.originalName), fileInfoNode(file, sizeLabel, isMd), fileActionsNode(showConvert));

  el.querySelector('.download').addEventListener('click', async () => {
    // Fetch with header so the unlock token never appears in the URL / logs.
    try {
      const res = await fetch(`/api/files/${file.id}`, {
        headers: padAuthHeaders(file.padId || state.currentPadId),
      });
      if (!res.ok) {
        const data = await res.json().catch(() => ({}));
        throw new Error(data.error || `HTTP ${res.status}`);
      }
      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement('a');
      a.href = url;
      a.download = file.originalName;
      a.style.display = 'none';
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(url), 10000);
    } catch (e) {
      showToast(e.message || '下载失败');
    }
  });

  const previewName = el.querySelector('.file-name.is-previewable');
  if (previewName) {
    previewName.addEventListener('click', async () => {
      // Preview lives in preview.js — importing it from ws.js yielded
      // `undefined` and made the click handler throw, which silently disabled
      // Markdown preview entirely.
      const { openMarkdownPreview } = await import('./preview.js');
      openMarkdownPreview(file);
    });
  }

  const convertBtn = el.querySelector('.convert');
  if (convertBtn) {
    convertBtn.addEventListener('click', async () => {
      convertBtn.disabled = true;
      convertBtn.classList.add('loading');
      convertBtn.title = '正在转换';
      try {
        const data = await convertFileApi(file.id, file.padId);
        removeLocalFile(file.id);
        upsertLocalFile(data);
        if ((file.padId || state.currentPadId) === state.currentPadId) {
          removeFileFromList(file.id);
          addFileToList(data, true);
          updateFilesEmpty();
        }
        showToast(`已转换 ${data.originalName}`);
        convertBtn.classList.remove('loading');
        convertBtn.classList.add('success');
        convertBtn.title = '已经转换过';
      } catch (e) {
        showToast(e.message);
        convertBtn.classList.remove('loading');
        convertBtn.disabled = false;
        convertBtn.title = '转为 Markdown';
      }
    });
  }

  el.querySelector('.delete').addEventListener('click', async () => {
    const { showConfirmModal } = await import('./modals.js');
    showConfirmModal(
      '删除这个文件？',
      `会永久删除「${file.originalName}」。`,
      '删除',
      async () => {
        try {
          await deleteFileApi(file.id, file.padId);
          removeLocalFile(file.id);
          removeFileFromList(file.id);
        } catch (e) {
          showToast(e.message, 'error');
        }
      }
    );
  });

  return el;
}

// --- File List Management ---

export function addFileToList(file, prepend = false) {
  const list = $('#files-list');
  const existing = list.querySelector(`[data-id="${CSS.escape(file.id)}"]`);
  if (existing) {
    if (existing.style.opacity === '0') existing.remove();
    else return;
  }
  const el = createFileElement(file);
  if (prepend) list.prepend(el);
  else list.appendChild(el);
}

export function removeFileFromList(fileId) {
  const el = $(`#files-list [data-id="${CSS.escape(fileId)}"]`);
  if (el) {
    el.style.transition = 'opacity 0.2s, transform 0.2s';
    el.style.opacity = '0';
    el.style.transform = 'translateX(-20px)';
    setTimeout(() => {
      el.remove();
      updateFilesEmpty();
    }, 200);
    return;
  }
  updateFilesEmpty();
}

export function renderFilesList(files) {
  const list = $('#files-list');
  list.innerHTML = '';
  files.forEach((file) => addFileToList(file));
  updateFilesEmpty();
}

export function updateFilesEmpty() {
  const empty = $('#files-empty');
  const list = $('#files-list');
  empty.hidden = list.children.length > 0;
  const searchBar = $('#file-search-bar');
  const totalFiles = list.children.length;
  if (searchBar.dataset.manualOpen !== '1') {
    searchBar.hidden = totalFiles < 4;
  }
}

// --- File Search ---

export function initFileSearch() {
  $('#file-search').addEventListener('input', (e) => {
    const query = e.target.value.toLowerCase().trim();
    document.querySelectorAll('#files-list .file-item').forEach((el) => {
      const name = (el.querySelector('.file-name')?.textContent || '').toLowerCase();
      el.style.display = (!query || name.includes(query)) ? '' : 'none';
    });
  });
}

// --- Time Label Updater ---

let timeLabelInterval = null;

export function startTimeLabelUpdater() {
  if (timeLabelInterval) return;
  const tick = () => {
    document.querySelectorAll('.file-item').forEach((el) => {
      const meta = el.querySelector('.file-meta');
      if (!meta) return;
      const createdAt = Number(el.dataset.createdAt);
      const size = meta.dataset.size || '';
      meta.textContent = `${size} · ${timeAgo(createdAt)}`;
    });
  };
  tick();
  timeLabelInterval = setInterval(tick, 60000);
}

export function stopTimeLabelUpdater() {
  clearInterval(timeLabelInterval);
  timeLabelInterval = null;
}

// --- File Upload ---

const INLINE_IMAGE_TYPES = new Set([
  'image/apng', 'image/avif', 'image/bmp', 'image/gif', 'image/jpeg', 'image/png',
  'image/tiff', 'image/vnd.microsoft.icon', 'image/webp', 'image/x-icon',
]);

export function isInlineImageType(type) {
  return INLINE_IMAGE_TYPES.has(type);
}

export async function uploadPadAttachment(file, padId, onProgress) {
  const formData = new FormData();
  formData.append('padId', String(padId));
  if (state.wsId && state.ws?.padId === padId) formData.append('_wsId', state.wsId);
  formData.append('file', file, file.name);

  const uploadedFile = await uploadWithProgress(formData, getPadToken(padId), onProgress);
  upsertLocalFile(uploadedFile);
  if (padId === state.currentPadId) {
    addFileToList(uploadedFile, true);
    updateFilesEmpty();
  }
  return uploadedFile;
}

/**
 * Collect files from a ClipboardData object.
 * Handles two cases:
 *   1. Real files copied from OS file manager  → clipboardData.files
 *   2. Screenshot / image data from clipboard  → clipboardData.items (image/* blobs)
 * Returns an array of File objects ready for upload.
 */
function collectClipboardFiles(clipboardData) {
  if (!clipboardData) return [];

  // Case 1: actual files (e.g. copied from Finder / Explorer)
  const realFiles = Array.from(clipboardData.files).filter((f) => f.size > 0);
  if (realFiles.length > 0) return realFiles;

  // Case 2: image blob from screenshot or "Copy Image"
  const imageFiles = [];
  const ts = new Date().toISOString().replace(/[:.]/g, '-').replace('T', '_').slice(0, 19);
  let imgIdx = 0;
  for (const item of Array.from(clipboardData.items)) {
    if (item.kind !== 'file' || !item.type.startsWith('image/')) continue;
    const blob = item.getAsFile();
    if (!blob || blob.size === 0) continue;
    const ext = item.type.split('/')[1]?.replace('jpeg', 'jpg') || 'png';
    const suffix = imageFiles.length > 0 ? `-${++imgIdx}` : '';
    const name = `pasted-${ts}${suffix}.${ext}`;
    imageFiles.push(new File([blob], name, { type: item.type }));
  }
  return imageFiles;
}

export function initFileUpload() {
  const fileInput = $('#file-input');
  const dropOverlay = $('#drop-overlay');
  let dragCounter = 0;

  function hasDraggedFiles(e) {
    const types = e.dataTransfer?.types;
    if (!types) return false;
    if (typeof types.includes === 'function') return types.includes('Files');
    if (typeof types.contains === 'function') return types.contains('Files');
    return Array.from(types).includes('Files');
  }

  fileInput.addEventListener('change', (e) => {
    const files = Array.from(e.target.files);
    if (files.length > 0) showUploadConfirm(files);
    e.target.value = '';
  });

  document.addEventListener('dragenter', (e) => {
    if (!hasDraggedFiles(e)) return;
    e.preventDefault();
    dragCounter++;
    dropOverlay.classList.add('visible');
  });

  document.addEventListener('dragleave', (e) => {
    if (!hasDraggedFiles(e)) return;
    e.preventDefault();
    dragCounter--;
    if (dragCounter <= 0) {
      dragCounter = 0;
      dropOverlay.classList.remove('visible');
    }
  });

  document.addEventListener('dragover', (e) => {
    if (!hasDraggedFiles(e)) return;
    e.preventDefault();
  });

  document.addEventListener('drop', (e) => {
    if (!hasDraggedFiles(e)) return;
    e.preventDefault();
    dragCounter = 0;
    dropOverlay.classList.remove('visible');
    const files = Array.from(e.dataTransfer.files);
    if (files.length > 0) showUploadConfirm(files);
  });

  // Paste-to-upload: press Ctrl+V / Cmd+V anywhere on the page to upload a file
  // copied from the OS file manager. We key off the clipboard *content* (does it
  // hold files?) rather than mouse position — the common flow is Cmd+Tab back to
  // the browser then paste, where no pointerenter fires, so a hover requirement
  // silently breaks it. clipboardData.files is empty when only text is on the
  // clipboard, so this never disturbs pasting text into the notepad.
  //
  // The editor handles its image paste before the event bubbles here.
  document.addEventListener('paste', (e) => {
    if (e.defaultPrevented) return;
    const files = collectClipboardFiles(e.clipboardData);
    if (files.length === 0) return;

    e.preventDefault();
    showUploadConfirm(files);
  });
}

function uploadConfirmItem(file) {
  const isLarge = file.size > MAX_FILE_SIZE;
  const canCv = isConvertible(file.name) && file.size <= state.convertCapabilities.maxBytes;
  const item = document.createElement('div');
  item.className = 'upload-confirm-item';
  if (isLarge) item.style.opacity = '0.5';
  const icon = document.createElement('div');
  icon.className = 'file-icon';
  icon.textContent = fileIcon(file.name);
  const name = document.createElement('span');
  name.className = 'upload-confirm-name';
  name.title = file.name;
  name.textContent = file.name;
  item.append(icon, name);
  if (canCv && !isLarge) item.append(uploadBadge('可转 Markdown', ''));
  if (isLarge) item.append(uploadBadge('太大了', ' warn'));
  return item;
}

function uploadBadge(text, extraClass) {
  const badge = document.createElement('span');
  badge.className = `upload-confirm-badge${extraClass}`;
  badge.textContent = text;
  return badge;
}

// --- Upload Confirm Modal ---

function showUploadConfirm(files) {
  const modal = $('#upload-confirm-modal');
  const list = $('#upload-confirm-list');
  list.replaceChildren();

  for (const file of files) {
    list.appendChild(uploadConfirmItem(file));
  }

  openModal(modal);

  $('#upload-confirm-cancel').onclick = () => {
    closeModal(modal);
    const queue = files.map((file) => ({ file, shouldConvert: false }));
    processUploadQueue(queue);
  };

  $('#upload-confirm-ok').onclick = () => {
    closeModal(modal);
    const queue = files.map((file) => ({
      file,
      shouldConvert: isConvertible(file.name) && file.size <= state.convertCapabilities.maxBytes,
    }));
    processUploadQueue(queue);
  };
}

let failedUploads = [];

async function processUploadQueue(queue) {
  const CONCURRENCY = 3;
  const progress = $('#upload-progress');
  const progressFill = progress.querySelector('.progress-fill');
  const progressText = progress.querySelector('.progress-text');
  progress.hidden = false;
  progressFill.style.width = '0%';
  progressText.textContent = `正在上传 0/${queue.length}`;
  failedUploads = [];
  const retryBtn = progress.querySelector('.upload-retry-btn');
  if (retryBtn) retryBtn.remove();

  let completed = 0;
  let idx = 0;
  async function worker() {
    while (idx < queue.length) {
      const i = idx++;
      const { file, shouldConvert } = queue[i];
      const ok = await uploadFile(file, shouldConvert, (filePercent) => {
        const overall = Math.round(((completed + filePercent / 100) / queue.length) * 100);
        progressFill.style.width = `${overall}%`;
        progressText.textContent = `正在上传 ${completed}/${queue.length}`;
      });
      if (!ok) failedUploads.push({ file, shouldConvert });
      completed++;
      progressFill.style.width = `${Math.round((completed / queue.length) * 100)}%`;
      progressText.textContent = completed < queue.length
        ? `正在上传 ${completed}/${queue.length}`
        : `已上传 ${queue.length} 个文件`;
    }
  }
  await Promise.all(Array.from({ length: Math.min(CONCURRENCY, queue.length) }, () => worker()));
  if (failedUploads.length > 0) {
    progressText.textContent = `${failedUploads.length} 个失败`;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'upload-retry-btn';
    btn.textContent = '重试';
    btn.addEventListener('click', () => {
      const retry = failedUploads.slice();
      processUploadQueue(retry);
    });
    progress.appendChild(btn);
    return;
  }
  setTimeout(() => { progress.hidden = true; }, 500);
}

async function uploadFile(file, shouldConvert = false, onProgress) {
  if (file.size > MAX_FILE_SIZE) {
    showToast(`Skipped: ${file.name} (too large)`, 'error');
    return false;
  }

  const padId = state.currentPadId;

  try {
    const uploadedFile = await uploadPadAttachment(file, padId, onProgress);
    showToast(`已上传 ${file.name}`, 'success');

    if (shouldConvert && isConvertible(uploadedFile.originalName) && uploadedFile.size <= state.convertCapabilities.maxBytes) {
      const convertBtn = document.querySelector(`#files-list [data-id="${CSS.escape(uploadedFile.id)}"] .convert`);
      if (convertBtn) {
        convertBtn.disabled = true;
        convertBtn.title = '正在转换';
        convertBtn.classList.add('loading');
      }
      try {
        const data = await convertFileApi(uploadedFile.id, padId);
        removeLocalFile(uploadedFile.id);
        upsertLocalFile(data);
        if (padId === state.currentPadId) {
          removeFileFromList(uploadedFile.id);
          addFileToList(data, true);
          updateFilesEmpty();
        }
        showToast(`已转换 ${data.originalName}`);
        if (convertBtn) {
          convertBtn.classList.remove('loading');
          convertBtn.classList.add('success');
          convertBtn.title = '已经转换过';
        }
      } catch (e) {
        showToast(`转换失败：${e.message}`);
        if (convertBtn) {
          convertBtn.classList.remove('loading');
          convertBtn.disabled = false;
          convertBtn.title = '转为 Markdown';
        }
      }
    }
  } catch (e) {
    showToast(e.message, 'error');
    return false;
  }
  return true;
}

