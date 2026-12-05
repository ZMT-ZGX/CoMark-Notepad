/**
 * CoMark-Notepad — Markdown Preview module
 *
 * Handles loading and rendering file content with DOMPurify sanitization,
 * plus a floating TOC (h1–h3) that scrolls the preview body smoothly.
 */

import { state, $, padAuthHeaders, findPad, getPadToken, showToast } from './core.js';
import { openModal, closeModal } from './modal-manager.js';
import { isInlineImageType } from './files.js';

let activePreview;

function disposePreview() {
  if (!activePreview) return;
  activePreview.controller.abort();
  for (const url of activePreview.urls) URL.revokeObjectURL(url);
  activePreview = null;
  $('#preview-body').replaceChildren();
}

function beginPreview(title) {
  disposePreview();
  const preview = { controller: new AbortController(), urls: [] };
  activePreview = preview;
  $('#preview-title').textContent = title;
  const body = $('#preview-body');
  body.className = 'preview-body is-loading';
  body.textContent = '正在排版';
  const toc = $('#preview-toc');
  toc.hidden = true;
  toc.replaceChildren();
  openModal('preview-modal');
  return preview;
}

function isActive(preview) {
  return preview === activePreview && !$('#preview-modal').hidden;
}

async function loadAttachmentImage(preview, img, src, padId) {
  try {
    const res = await fetch(src, {
      headers: padAuthHeaders(padId),
      signal: preview.controller.signal,
      redirect: 'error',
    });
    const mime = res.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
    if (!res.ok || !isInlineImageType(mime)) return;
    const blob = await res.blob();
    if (!isActive(preview)) return;
    const url = URL.createObjectURL(blob);
    preview.urls.push(url);
    img.src = url;
  } catch (err) {
    if (err.name !== 'AbortError') console.warn('Could not load preview image', err);
  }
}

function renderMarkdown(preview, markdown, padId) {
  if (!isActive(preview)) return;
  const body = $('#preview-body');
  body.className = 'preview-body';
  if (typeof marked === 'undefined' || typeof DOMPurify === 'undefined') {
    const plain = document.createElement('pre');
    plain.textContent = markdown;
    body.replaceChildren(plain);
    return;
  }

  const fragment = DOMPurify.sanitize(marked.parse(markdown, { async: false }), {
    RETURN_DOM_FRAGMENT: true,
    FORBID_TAGS: ['style', 'form', 'input', 'button', 'template', 'noscript', 'iframe'],
    FORBID_ATTR: ['style', 'srcdoc', 'formaction'],
  });
  const attachments = [];
  for (const img of fragment.querySelectorAll('img')) {
    const src = img.getAttribute('src');
    if (!src || !/^\/api\/files\/[a-zA-Z0-9_-]+$/.test(src)) continue;
    img.removeAttribute('src');
    img.removeAttribute('srcset');
    attachments.push({ img, src });
  }
  body.replaceChildren(fragment);
  buildToc(body, $('#preview-toc'));
  for (const { img, src } of attachments) void loadAttachmentImage(preview, img, src, padId);
}

export async function openMarkdownPreview(file) {
  const preview = beginPreview(file.originalName);
  const padId = file.padId || state.currentPadId;
  try {
    const res = await fetch(`/api/files/${file.id}`, {
      headers: padAuthHeaders(padId),
      signal: preview.controller.signal,
    });
    if (!res.ok) {
      const data = await res.json().catch(() => ({}));
      throw new Error(data.error || `HTTP ${res.status}`);
    }
    renderMarkdown(preview, await res.text(), padId);
  } catch (err) {
    if (!isActive(preview)) return;
    const body = $('#preview-body');
    body.className = 'preview-body is-error';
    body.textContent = err.message || '无法加载预览';
  }
}

export function openPadPreview() {
  const padId = state.currentPadId;
  const pad = findPad(padId);
  if (!pad) return;
  if (pad.hasPassword && !getPadToken(padId)) {
    showToast('请先解锁这份手记');
    return;
  }
  const preview = beginPreview(pad.title || `手记 ${pad.id}`);
  renderMarkdown(preview, $('#text-input').value, padId);
}

function buildToc(bodyEl, tocEl) {
  if (!tocEl) return;
  const headings = bodyEl.querySelectorAll('h1, h2, h3');
  if (headings.length < 2) {
    tocEl.hidden = true;
    return;
  }
  tocEl.hidden = false;
  const frag = document.createDocumentFragment();
  headings.forEach((h, i) => {
    const id = `toc-heading-${i}`;
    h.id = id;
    const level = Number(h.tagName[1]); // 1, 2, or 3
    const item = document.createElement('div');
    item.className = `toc-item toc-level-${level}`;
    item.textContent = h.textContent || '';
    item.addEventListener('click', (e) => {
      e.preventDefault();
      h.scrollIntoView({ behavior: 'smooth', block: 'start' });
    });
    frag.appendChild(item);
  });
  tocEl.innerHTML = '';
  tocEl.appendChild(frag);
}

export function closeMarkdownPreview() {
  closeModal('preview-modal');
  disposePreview();
}

export function initPreview() {
  $('#preview-close').addEventListener('click', closeMarkdownPreview);
  $('#pad-preview-btn').addEventListener('click', openPadPreview);
  const modal = $('#preview-modal');
  // Escape and mobile gestures close the overlay through the modal manager.
  const observer = new MutationObserver(() => {
    if (modal.hidden) disposePreview();
  });
  observer.observe(modal, { attributes: true, attributeFilter: ['hidden'] });
}
