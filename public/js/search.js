/**
 * CoMark-Notepad — Full-text search UI
 *
 * Toggleable search bar in the header. Queries /api/search which uses
 * SQLite FTS5 underneath. Results clickable to switch pads.
 */

import { $, padAuthHeaders, findPad } from './core.js';
import { switchPad } from './pads.js';

const SEARCH_DEBOUNCE_MS = 300;

let debounceTimer = null;
let searchAbort = null;
let lastQuery = '';
let searchSeq = 0;

export function toggleSearch() {
  const bar = $('#search-bar');
  const input = $('#search-input');
  if (!bar || !input) return;
  if (bar.hidden) {
    bar.hidden = false;
    input.focus();
  } else {
    closeSearch();
  }
}

export function initSearch() {
  const btn = $('#search-btn');
  const bar = $('#search-bar');
  const input = $('#search-input');
  const closeBtn = $('#search-close');

  if (!btn || !bar || !input) return;

  btn.addEventListener('click', toggleSearch);

  closeBtn.addEventListener('click', closeSearch);

  input.addEventListener('input', () => {
    clearTimeout(debounceTimer);
    if (searchAbort) searchAbort.abort();
    const q = input.value.trim();
    if (!q) {
      lastQuery = '';
      searchSeq++;
      $('#search-results').replaceChildren();
      return;
    }
    debounceTimer = setTimeout(() => runSearch(q), SEARCH_DEBOUNCE_MS);
  });

  bar.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      closeSearch();
    }
  });
}

function closeSearch() {
  clearTimeout(debounceTimer);
  debounceTimer = null;
  if (searchAbort) searchAbort.abort();
  searchAbort = null;
  lastQuery = '';
  searchSeq++;
  const bar = $('#search-bar');
  if (!bar) return;
  bar.hidden = true;
  $('#search-input').value = '';
  $('#search-results').replaceChildren();
}

async function runSearch(q) {
  const resultsEl = $('#search-results');
  const seq = ++searchSeq;
  lastQuery = q;
  if (searchAbort) searchAbort.abort();
  searchAbort = new AbortController();
  try {
    const res = await fetch(`/api/search?q=${encodeURIComponent(q)}`, {
      headers: padAuthHeaders(),
      signal: searchAbort.signal,
    });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const data = await res.json();
    if (seq !== searchSeq || q !== lastQuery || $('#search-bar').hidden) return;
    renderResults(data.results || [], q);
  } catch (e) {
    if (e && e.name === 'AbortError') return;
    if (seq !== searchSeq || $('#search-bar').hidden) return;
    showSearchEmpty(resultsEl, '搜索失败');
  }
}

// Server wraps FTS matches in U+E000 / U+E001 (not HTML). Escape the whole
// snippet so pad content cannot inject tags, then turn only those delimiters
// into <mark> highlights.
const SNIPPET_MARK_OPEN = '\uE000';
const SNIPPET_MARK_CLOSE = '\uE001';

function showSearchEmpty(el, message) {
  const empty = document.createElement('div');
  empty.className = 'search-empty';
  empty.textContent = message;
  el.replaceChildren(empty);
}

function appendSnippet(parent, snippet, fallback) {
  const raw = snippet ? String(snippet).slice(0, 120) : String(fallback || '').slice(0, 120);
  if (!snippet) {
    parent.textContent = raw;
    return;
  }
  raw.split(SNIPPET_MARK_OPEN).forEach((part, index) => {
    if (index === 0) {
      parent.append(document.createTextNode(part));
      return;
    }
    const closeAt = part.indexOf(SNIPPET_MARK_CLOSE);
    if (closeAt < 0) {
      parent.append(document.createTextNode(part));
      return;
    }
    const mark = document.createElement('mark');
    mark.textContent = part.slice(0, closeAt);
    parent.append(mark, document.createTextNode(part.slice(closeAt + 1)));
  });
}

function buildSearchResult(result, q) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'search-result';
  btn.dataset.padId = String(result.id);
  const idEl = document.createElement('div');
  idEl.className = 'search-result-id';
  const kindTag = result.kind === 'pad-id' ? ' · 直达' : result.kind === 'meta-filter' ? ' · 筛选' : '';
  idEl.textContent = `${result.title ? `${result.title} · ` : '手记 '}${result.id}${kindTag}`;
  const snippet = document.createElement('div');
  snippet.className = 'search-result-snippet';
  if (result.kind === 'meta-filter') {
    const pad = findPad(result.id);
    const parts = [];
    if (pad?.pinned) parts.push('已置顶');
    if (pad?.folder) parts.push(`分组：${pad.folder}`);
    if (pad?.tags?.length) parts.push(pad.tags.map((t) => `#${t}`).join(' '));
    snippet.textContent = parts.join(' · ') || '匹配当前筛选条件';
  } else {
    appendSnippet(snippet, result.snippet, result.content);
  }
  btn.append(idEl, snippet);
  btn.addEventListener('click', async () => {
    const padId = Number(btn.dataset.padId);
    if (!padId) return;
    await switchPad(padId);
    closeSearch();
    highlightMatch(q || lastQuery);
  });
  return btn;
}

function renderResults(results, q) {
  const el = $('#search-results');
  if (results.length === 0) {
    showSearchEmpty(el, '没有匹配');
    return;
  }
  el.replaceChildren(...results.map((result) => buildSearchResult(result, q)));
}

function highlightMatch(q) {
  if (!q) return;
  const ta = $('#text-input');
  if (!ta) return;
  const idx = ta.value.toLowerCase().indexOf(q.toLowerCase());
  if (idx < 0) return;
  ta.focus();
  try { ta.setSelectionRange(idx, idx + q.length); } catch {}
}

