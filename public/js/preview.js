/**
 * CoMark-Notepad — Markdown Preview module
 *
 * Handles loading and rendering file content with DOMPurify sanitization,
 * plus a floating TOC (h1–h3) that scrolls the preview body smoothly.
 */

import { state, $, padAuthHeaders, findPad, getPadToken, showToast } from './core.js';
import { openModal, closeModal } from './modal-manager.js';
import { isInlineImageType } from './files.js';

const PREVIEW_MARKDOWN_MAX_BYTES = 2 * 1024 * 1024;
const MAX_PREVIEW_IMAGES = 50;
const IMAGE_LOAD_CONCURRENCY = 4;
const SAFE_INLINE_IMAGE_RE = /^data:image\/(?:png|jpeg|gif|webp|avif);base64,[A-Za-z0-9+/=]+$/i;
const SAFE_ATTACHMENT_SRC_RE = /^\/api\/files\/[a-zA-Z0-9_-]+$/;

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

async function fetchAttachmentBlobUrl(preview, src, padId) {
  try {
    const res = await fetch(src, {
      headers: padAuthHeaders(padId),
      signal: preview.controller.signal,
      redirect: 'error',
    });
    const mime = res.headers.get('content-type')?.split(';')[0].trim().toLowerCase();
    if (!res.ok || !isInlineImageType(mime)) return null;
    const blob = await res.blob();
    if (!isActive(preview)) return null;
    const url = URL.createObjectURL(blob);
    preview.urls.push(url);
    return url;
  } catch (err) {
    if (err.name !== 'AbortError') console.warn('Could not load preview image', err);
    return null;
  }
}

async function loadAttachmentImages(preview, groups, padId) {
  const entries = [...groups.entries()].slice(0, MAX_PREVIEW_IMAGES);
  let cursor = 0;
  async function worker() {
    while (cursor < entries.length && isActive(preview)) {
      const [src, imgs] = entries[cursor++];
      const url = await fetchAttachmentBlobUrl(preview, src, padId);
      if (!url || !isActive(preview)) continue;
      for (const img of imgs) img.src = url;
    }
  }
  const workers = Array.from({ length: Math.min(IMAGE_LOAD_CONCURRENCY, entries.length) }, worker);
  await Promise.all(workers);
}

function isSafeLinkHref(href) {
  const trimmed = href.trim();
  if (!trimmed) return false;
  if (/^#(?:\/pad\/|\/trash\b)/i.test(trimmed)) return false;
  if (/^https?:\/\//i.test(trimmed) || /^mailto:/i.test(trimmed)) return true;
  if (/^#(?!\/)/.test(trimmed)) return true;
  // Relative path without scheme prefix or protocol-relative //
  if (/^\/(?!\/)/.test(trimmed)) return true;
  return !/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(trimmed) && !trimmed.startsWith('//');
}

function buildMarkedHtml(markdown) {
  if (typeof marked.Renderer !== 'function') {
    return marked.parse(markdown, { async: false });
  }
  const renderer = new marked.Renderer();
  renderer.checkbox = (token) => {
    const isChecked = typeof token === 'object' && token !== null ? !!token.checked : !!token;
    return `<span aria-hidden="true">${isChecked ? '☑' : '☐'}</span> `;
  };
  return marked.parse(markdown, { async: false, renderer });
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

  const fragment = DOMPurify.sanitize(buildMarkedHtml(markdown), {
    RETURN_DOM_FRAGMENT: true,
    USE_PROFILES: { html: true },
    SANITIZE_NAMED_PROPS: true,
    ALLOW_DATA_ATTR: false,
    FORBID_TAGS: [
      'style',
      'form',
      'input',
      'button',
      'template',
      'noscript',
      'iframe',
      'dialog',
      'textarea',
      'select',
      'option',
      'audio',
      'video',
      'source',
      'track',
    ],
    FORBID_ATTR: [
      'id',
      'name',
      'class',
      'style',
      'srcdoc',
      'formaction',
      'popover',
      'popovertarget',
      'popovertargetaction',
      'download',
    ],
    ALLOWED_URI_REGEXP:
      /^(?:(?:https?|mailto):|data:image\/(?:png|jpeg|gif|webp|avif);base64,[A-Za-z0-9+/=]+$|\/(?!\/)|#(?!\/(?:pad\/|trash\b))|[^:/?#\s]+(?:[/?#]|$))/i,
  });

  for (const a of fragment.querySelectorAll('a')) {
    const href = a.getAttribute('href');
    if (!href || !isSafeLinkHref(href)) {
      a.removeAttribute('href');
      continue;
    }
    if (/^https?:\/\//i.test(href.trim())) {
      a.setAttribute('target', '_blank');
      a.setAttribute('rel', 'noopener noreferrer');
    }
  }

  const attachmentGroups = new Map();
  for (const img of fragment.querySelectorAll('img')) {
    img.removeAttribute('srcset');
    const src = (img.getAttribute('src') || '').trim();
    if (!src) {
      img.removeAttribute('src');
      continue;
    }
    if (SAFE_ATTACHMENT_SRC_RE.test(src)) {
      img.removeAttribute('src');
      let list = attachmentGroups.get(src);
      if (!list) {
        list = [];
        attachmentGroups.set(src, list);
      }
      list.push(img);
      continue;
    }
    if (!SAFE_INLINE_IMAGE_RE.test(src) && !/^https?:\/\//i.test(src)) {
      img.removeAttribute('src');
    }
  }
  body.replaceChildren(fragment);
  buildToc(body, $('#preview-toc'));
  if (attachmentGroups.size > 0) void loadAttachmentImages(preview, attachmentGroups, padId);
}

export async function openMarkdownPreview(file) {
  const preview = beginPreview(file.originalName);
  const padId = file.padId || state.currentPadId;
  try {
    if (typeof file.size === 'number' && file.size > PREVIEW_MARKDOWN_MAX_BYTES) {
      throw new Error('文件过大，请下载后查看');
    }
    const res = await fetch(`/api/files/${encodeURIComponent(file.id)}`, {
      headers: padAuthHeaders(padId),
      signal: preview.controller.signal,
    });
    if (!res.ok) {
      const data = await res.json().catch(() => ({}));
      throw new Error(data.error || `HTTP ${res.status}`);
    }
    const contentLen = Number(res.headers.get('content-length') || 0);
    if (Number.isFinite(contentLen) && contentLen > PREVIEW_MARKDOWN_MAX_BYTES) {
      preview.controller.abort();
      throw new Error('文件过大，请下载后查看');
    }
    const text = await res.text();
    if (new Blob([text]).size > PREVIEW_MARKDOWN_MAX_BYTES) {
      throw new Error('文件过大，请下载后查看');
    }
    renderMarkdown(preview, text, padId);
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

function closeMarkdownPreview() {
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
