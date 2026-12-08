/**
 * CoMark-Notepad — 编辑器手感增强模块
 *
 * 包含 Markdown 快捷工具栏（基于 execCommand 保留原生撤销栈）、
 * 智能缩进 / 列表与任务自动续行 / 选区包裹 / 行上下移动、
 * [[ 双链自动补全浮层，以及桌面端实时分栏预览与双向滚动同步。
 */

import { state, $, findPad, getPadToken, showToast } from './core.js';
import { renderMarkdownInto } from './preview.js';
import { isReadOnly } from './write-access.js';

const SPLIT_PREF_KEY = 'comark-split-preview';
const SPLIT_MIN_WIDTH = 900;
const SPLIT_DEBOUNCE_MS = 120;
const TAB_INDENT = '  ';

const WRAP_KEY_PAIRS = {
  '*': ['*', '*'],
  _: ['_', '_'],
  '~': ['~', '~'],
  '`': ['`', '`'],
  '"': ['"', '"'],
  "'": ["'", "'"],
  '(': ['(', ')'],
  '[': ['[', ']'],
};

const TOOLBAR_WRAPS = {
  bold: ['**', '**', '粗体文字'],
  italic: ['*', '*', '斜体文字'],
  strike: ['~~', '~~', '删除线文字'],
  code: ['`', '`', 'code'],
};

let splitTimer = null;
let splitCtx = null;
let splitEnabled = false;
let splitApplied = null;
let scrollLock = null;
let wikiMatches = [];
let wikiIndex = 0;
let wikiRange = null;

function isDesktopSplitSupported() {
  return window.innerWidth >= SPLIT_MIN_WIDTH;
}

function getSplitPref() {
  try {
    return localStorage.getItem(SPLIT_PREF_KEY) === '1';
  } catch {
    return false;
  }
}

function saveSplitPref(val) {
  try {
    localStorage.setItem(SPLIT_PREF_KEY, val ? '1' : '0');
  } catch {}
}

/**
 * 保留原生 Ctrl/Cmd+Z 撤销栈的局部文本替换。
 */
function replaceEditorRange(ta, start, end, insertText, selStart = start + insertText.length, selEnd = selStart) {
  ta.focus();
  ta.setSelectionRange(start, end);
  let inserted = false;
  try {
    inserted = typeof document.execCommand === 'function' && document.execCommand('insertText', false, insertText) === true;
  } catch {
    inserted = false;
  }
  if (!inserted) {
    ta.setRangeText(insertText, start, end, 'select');
    ta.dispatchEvent(new window.Event('input', { bubbles: true }));
  }
  try {
    ta.setSelectionRange(selStart, selEnd);
  } catch {}
}

function getSelectedLineSpan(value, selStart, selEnd) {
  const blockStart = value.lastIndexOf('\n', Math.max(0, selStart - 1)) + 1;
  const searchFrom = selEnd > selStart && value[selEnd - 1] === '\n' ? selEnd - 1 : selEnd;
  const nextNl = value.indexOf('\n', searchFrom);
  const blockEnd = nextNl === -1 ? value.length : nextNl;
  return { blockStart, blockEnd };
}

function toggleWrapSelection(ta, open, close, placeholder) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  const selected = value.slice(s, e);
  const before = value.slice(Math.max(0, s - open.length), s);
  const after = value.slice(e, e + close.length);

  if (before === open && after === close) {
    replaceEditorRange(ta, s - open.length, e + close.length, selected, s - open.length, e - open.length);
    return;
  }
  if (selected.startsWith(open) && selected.endsWith(close) && selected.length >= open.length + close.length) {
    const inner = selected.slice(open.length, selected.length - close.length);
    replaceEditorRange(ta, s, e, inner, s, s + inner.length);
    return;
  }
  const inner = selected || placeholder;
  const text = `${open}${inner}${close}`;
  replaceEditorRange(ta, s, e, text, s + open.length, s + open.length + inner.length);
}

function toggleLinePrefix(ta, prefix, { cycleHeadings = false } = {}) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  const { blockStart, blockEnd } = getSelectedLineSpan(value, s, e);
  const lines = value.slice(blockStart, blockEnd).split('\n');

  let updated;
  if (cycleHeadings) {
    updated = lines.map((line) => {
      const m = /^(#{1,3})\s+(.*)$/.exec(line);
      if (!m) return `# ${line}`;
      if (m[1].length < 3) return `${'#'.repeat(m[1].length + 1)} ${m[2]}`;
      return m[2];
    });
  } else {
    const allHave = lines.every((line) => line.startsWith(prefix));
    updated = lines.map((line) => (allHave ? line.slice(prefix.length) : `${prefix}${line}`));
  }

  const nextBlock = updated.join('\n');
  replaceEditorRange(ta, blockStart, blockEnd, nextBlock, blockStart, blockStart + nextBlock.length);
}

function toggleTaskOrBullet(ta) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  const { blockStart, blockEnd } = getSelectedLineSpan(value, s, e);
  const lines = value.slice(blockStart, blockEnd).split('\n');
  const updated = lines.map((line) => {
    const taskMatch = /^(\s*[-*+]\s+)\[([ xX])\](\s+.*)$/.exec(line);
    if (taskMatch) {
      const nextMark = taskMatch[2] === ' ' ? 'x' : ' ';
      return `${taskMatch[1]}[${nextMark}]${taskMatch[3]}`;
    }
    if (/^\s*-\s+/.test(line)) return line.replace(/^(\s*)-\s+/, '$1');
    return `- ${line}`;
  });
  const nextBlock = updated.join('\n');
  replaceEditorRange(ta, blockStart, blockEnd, nextBlock, blockStart, blockStart + nextBlock.length);
}

function insertCodeBlock(ta) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  const selected = value.slice(s, e);
  const needLead = s > 0 && value[s - 1] !== '\n' ? '\n' : '';
  const needTrail = e < value.length && value[e] !== '\n' ? '\n' : '';
  const inner = selected || 'code';
  const block = `${needLead}\`\`\`\n${inner}\n\`\`\`${needTrail}`;
  const innerStart = s + needLead.length + 4;
  replaceEditorRange(ta, s, e, block, innerStart, innerStart + inner.length);
}

function insertLink(ta) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  const selected = value.slice(s, e);
  if (/^https?:\/\/\S+$/i.test(selected)) {
    const label = '链接标题';
    replaceEditorRange(ta, s, e, `[${label}](${selected})`, s + 1, s + 1 + label.length);
    return;
  }
  const label = selected || '链接文字';
  const url = 'https://';
  const text = `[${label}](${url})`;
  const urlStart = s + label.length + 3;
  replaceEditorRange(ta, s, e, text, urlStart, urlStart + url.length);
}

function insertTable(ta) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  const lead = s > 0 && value[s - 1] !== '\n' ? '\n' : '';
  const trail = e < value.length && value[e] !== '\n' ? '\n' : '';
  const tpl = '| 列 1 | 列 2 |\n| --- | --- |\n| 内容 | 内容 |';
  replaceEditorRange(ta, s, e, `${lead}${tpl}${trail}`, s + lead.length + 2, s + lead.length + 5);
}

function applyToolbarAction(action) {
  const ta = $('#text-input');
  if (!ta) return;
  if (isReadOnly() || ta.readOnly) {
    showToast('只读模式下无法修改正文', 'error');
    return;
  }
  if (TOOLBAR_WRAPS[action]) {
    const [open, close, ph] = TOOLBAR_WRAPS[action];
    toggleWrapSelection(ta, open, close, ph);
    return;
  }
  if (action === 'heading') toggleLinePrefix(ta, '# ', { cycleHeadings: true });
  else if (action === 'ul') toggleLinePrefix(ta, '- ');
  else if (action === 'task') toggleLinePrefix(ta, '- [ ] ');
  else if (action === 'quote') toggleLinePrefix(ta, '> ');
  else if (action === 'codeblock') insertCodeBlock(ta);
  else if (action === 'link') insertLink(ta);
  else if (action === 'table') insertTable(ta);
}

function handleTabIndent(ta, shiftKey) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  if (s === e && !shiftKey) {
    replaceEditorRange(ta, s, e, TAB_INDENT, s + TAB_INDENT.length, s + TAB_INDENT.length);
    return;
  }
  const { blockStart, blockEnd } = getSelectedLineSpan(value, s, e);
  const lines = value.slice(blockStart, blockEnd).split('\n');
  let firstDelta = 0;
  let totalDelta = 0;
  const updated = lines.map((line, idx) => {
    if (!shiftKey) {
      if (idx === 0) firstDelta = TAB_INDENT.length;
      totalDelta += TAB_INDENT.length;
      return `${TAB_INDENT}${line}`;
    }
    const match = /^ {1,2}|\t/.exec(line);
    const removed = match ? match[0].length : 0;
    if (idx === 0) firstDelta = -removed;
    totalDelta -= removed;
    return line.slice(removed);
  });
  const nextBlock = updated.join('\n');
  const nextStart = s === e ? Math.max(blockStart, s + firstDelta) : Math.max(blockStart, s + firstDelta);
  const nextEnd = Math.max(nextStart, e + totalDelta);
  replaceEditorRange(ta, blockStart, blockEnd, nextBlock, nextStart, nextEnd);
}

function handleSmartEnter(ta) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  if (s !== e) return false;
  const lineStart = value.lastIndexOf('\n', Math.max(0, s - 1)) + 1;
  const beforeCursor = value.slice(lineStart, s);
  const nextNl = value.indexOf('\n', s);
  const fullLine = value.slice(lineStart, nextNl === -1 ? value.length : nextNl);

  const taskM = /^(\s*[-*+]\s+\[[ xX]\]\s+)(.*)$/.exec(beforeCursor);
  if (taskM) {
    if (fullLine.trim() === taskM[1].trim()) {
      replaceEditorRange(ta, lineStart, s, '', lineStart, lineStart);
      return true;
    }
    const nextPrefix = taskM[1].replace(/\[[xX]\]/, '[ ]');
    replaceEditorRange(ta, s, s, `\n${nextPrefix}`);
    return true;
  }

  const orderedM = /^(\s*)(\d+)([.)]\s+)(.*)$/.exec(beforeCursor);
  if (orderedM) {
    if (fullLine.trim() === `${orderedM[2]}${orderedM[3]}`.trim()) {
      replaceEditorRange(ta, lineStart, s, '', lineStart, lineStart);
      return true;
    }
    const nextNum = Number(orderedM[2]) + 1;
    replaceEditorRange(ta, s, s, `\n${orderedM[1]}${nextNum}${orderedM[3]}`);
    return true;
  }

  const bulletM = /^(\s*[-*+]\s+)(.*)$/.exec(beforeCursor);
  if (bulletM) {
    if (fullLine.trim() === bulletM[1].trim()) {
      replaceEditorRange(ta, lineStart, s, '', lineStart, lineStart);
      return true;
    }
    replaceEditorRange(ta, s, s, `\n${bulletM[1]}`);
    return true;
  }

  const quoteM = /^(\s*(?:>\s?)+)(.*)$/.exec(beforeCursor);
  if (quoteM) {
    if (fullLine.trim() === quoteM[1].trim()) {
      replaceEditorRange(ta, lineStart, s, '', lineStart, lineStart);
      return true;
    }
    const cleanPrefix = quoteM[1].endsWith(' ') ? quoteM[1] : `${quoteM[1]} `;
    replaceEditorRange(ta, s, s, `\n${cleanPrefix}`);
    return true;
  }
  return false;
}

function handleMoveLines(ta, direction) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  const { blockStart, blockEnd } = getSelectedLineSpan(value, s, e);
  if (direction < 0) {
    if (blockStart === 0) return;
    const prevStart = value.lastIndexOf('\n', Math.max(0, blockStart - 2)) + 1;
    const prevLine = value.slice(prevStart, blockStart - 1);
    const block = value.slice(blockStart, blockEnd);
    const combined = `${block}\n${prevLine}`;
    const shift = -(prevLine.length + 1);
    replaceEditorRange(ta, prevStart, blockEnd, combined, s + shift, e + shift);
    return;
  }
  if (blockEnd >= value.length) return;
  const nextNl = value.indexOf('\n', blockEnd + 1);
  const nextEnd = nextNl === -1 ? value.length : nextNl;
  const nextLine = value.slice(blockEnd + 1, nextEnd);
  const block = value.slice(blockStart, blockEnd);
  const combined = `${nextLine}\n${block}`;
  const shift = nextLine.length + 1;
  replaceEditorRange(ta, blockStart, nextEnd, combined, s + shift, e + shift);
}

function duplicateSelectedLines(ta) {
  const { value, selectionStart: s, selectionEnd: e } = ta;
  const { blockStart, blockEnd } = getSelectedLineSpan(value, s, e);
  const block = value.slice(blockStart, blockEnd);
  const insert = `\n${block}`;
  const offset = block.length + 1;
  replaceEditorRange(ta, blockEnd, blockEnd, insert, s + offset, e + offset);
}

// --- [[ 双链自动补全 ---

export function hideWikiAutocomplete() {
  const box = $('#wiki-autocomplete');
  if (box) {
    box.hidden = true;
    box.replaceChildren();
  }
  wikiMatches = [];
  wikiIndex = 0;
  wikiRange = null;
}

function applyWikiCandidate(candidate) {
  const ta = $('#text-input');
  if (!ta || !wikiRange) return;
  const label = candidate.title || `#${candidate.id}`;
  const hasClosing = ta.value.slice(wikiRange.end, wikiRange.end + 2) === ']]';
  const text = hasClosing ? `[[${label}` : `[[${label}]]`;
  const cursorAfter = wikiRange.start + label.length + 4;
  replaceEditorRange(ta, wikiRange.start, wikiRange.end, text, cursorAfter, cursorAfter);
  hideWikiAutocomplete();
}

function renderWikiAutocomplete() {
  const box = $('#wiki-autocomplete');
  if (!box) return;
  if (wikiMatches.length === 0) {
    hideWikiAutocomplete();
    return;
  }
  box.replaceChildren();
  wikiMatches.forEach((pad, idx) => {
    const item = document.createElement('button');
    item.type = 'button';
    item.className = 'wiki-ac-item' + (idx === wikiIndex ? ' is-selected' : '');
    item.setAttribute('role', 'option');
    item.setAttribute('aria-selected', idx === wikiIndex ? 'true' : 'false');

    const titleSpan = document.createElement('span');
    titleSpan.className = 'wiki-ac-title';
    titleSpan.textContent = pad.title || `手记 ${pad.id}`;

    const idSpan = document.createElement('span');
    idSpan.className = 'wiki-ac-id';
    idSpan.textContent = `#${pad.id}`;

    item.append(titleSpan, idSpan);
    item.addEventListener('mousedown', (e) => {
      e.preventDefault();
      applyWikiCandidate(pad);
    });
    box.appendChild(item);
  });
  box.hidden = false;
}

function updateWikiAutocomplete(ta) {
  if (ta.readOnly || ta.selectionStart !== ta.selectionEnd) {
    hideWikiAutocomplete();
    return;
  }
  const cursor = ta.selectionStart;
  const prefix = ta.value.slice(Math.max(0, cursor - 40), cursor);
  const match = /\[\[([^[\]\n]{0,32})$/.exec(prefix);
  if (!match) {
    hideWikiAutocomplete();
    return;
  }
  const query = match[1].trim().toLowerCase();
  const candidates = state.pads.filter((p) => {
    if (p.id === state.currentPadId) return false;
    if (p.hasPassword && !getPadToken(p.id)) return false;
    if (!query) return true;
    return (
      String(p.id).includes(query) ||
      (p.title && p.title.toLowerCase().includes(query)) ||
      (p.folder && p.folder.toLowerCase().includes(query))
    );
  });
  wikiMatches = candidates.slice(0, 8);
  wikiIndex = 0;
  wikiRange = { start: cursor - match[0].length, end: cursor };
  renderWikiAutocomplete();
}

// --- 分栏实时预览 ---

function disposeSplitPreview() {
  if (splitTimer) {
    clearTimeout(splitTimer);
    splitTimer = null;
  }
  if (splitCtx) {
    splitCtx.controller.abort();
    for (const url of splitCtx.urls) URL.revokeObjectURL(url);
    splitCtx = null;
  }
  const body = $('#split-preview-body');
  if (body) body.replaceChildren();
}

function applySplitLayout() {
  const active = splitEnabled && isDesktopSplitSupported();
  if (active === splitApplied) return;
  splitApplied = active;
  const workspace = $('#editor-workspace');
  const pane = $('#split-preview-pane');
  const btn = $('#split-preview-btn');
  if (workspace) workspace.classList.toggle('is-split', active);
  if (pane) pane.hidden = !active;
  if (btn) {
    btn.setAttribute('aria-pressed', active ? 'true' : 'false');
    btn.classList.toggle('is-active', active);
  }
  if (!active) {
    disposeSplitPreview();
  } else {
    scheduleSplitPreview(true);
  }
}

export function refreshSplitPreview() {
  if (!splitEnabled || !isDesktopSplitSupported()) return;
  const padId = state.currentPadId;
  const pad = findPad(padId);
  const body = $('#split-preview-body');
  const ta = $('#text-input');
  if (!body || !ta) return;

  disposeSplitPreview();
  if (!pad) {
    body.textContent = '';
    return;
  }
  if (pad.hasPassword && !getPadToken(padId)) {
    body.className = 'preview-body is-error';
    body.textContent = '请先解锁手记以查看实时预览';
    return;
  }
  const ctx = {
    controller: new AbortController(),
    urls: [],
    isActive: () => splitEnabled && isDesktopSplitSupported() && splitCtx === ctx,
  };
  splitCtx = ctx;
  renderMarkdownInto(body, ta.value, padId, ctx);
}

function scheduleSplitPreview(immediate = false) {
  if (!splitEnabled || !isDesktopSplitSupported()) return;
  clearTimeout(splitTimer);
  if (immediate) {
    refreshSplitPreview();
    return;
  }
  splitTimer = setTimeout(refreshSplitPreview, SPLIT_DEBOUNCE_MS);
}

export function toggleSplitPreview() {
  if (!isDesktopSplitSupported()) {
    showToast('分栏预览仅支持 900px 及以上宽屏，可使用“预览”弹窗', 'info');
    return;
  }
  splitEnabled = !splitEnabled;
  saveSplitPref(splitEnabled);
  applySplitLayout();
}

export function setEditorToolbarReadOnly(readOnly) {
  const toolbar = $('#editor-toolbar');
  if (!toolbar) return;
  for (const btn of toolbar.querySelectorAll('[data-md-action]')) {
    btn.disabled = Boolean(readOnly);
  }
}

function syncScrollRatio(source, target, lockName) {
  if (scrollLock && scrollLock !== lockName) return;
  const srcMax = source.scrollHeight - source.clientHeight;
  const dstMax = target.scrollHeight - target.clientHeight;
  if (srcMax <= 0 || dstMax <= 0) return;
  scrollLock = lockName;
  target.scrollTop = (source.scrollTop / srcMax) * dstMax;
  requestAnimationFrame(() => {
    if (scrollLock === lockName) scrollLock = null;
  });
}

export function initEditorUx() {
  const toolbar = $('#editor-toolbar');
  const ta = $('#text-input');
  const splitBtn = $('#split-preview-btn');
  const splitPane = $('#split-preview-pane');
  if (!ta) return;

  if (toolbar) {
    toolbar.addEventListener('click', (e) => {
      const btn = e.target.closest('[data-md-action]');
      if (!btn) return;
      applyToolbarAction(btn.dataset.mdAction);
    });
  }

  if (splitBtn) {
    splitBtn.addEventListener('click', toggleSplitPreview);
  }

  splitEnabled = getSplitPref();
  applySplitLayout();

  window.addEventListener('resize', applySplitLayout);
  window.addEventListener('comark-pad-body', () => scheduleSplitPreview(true));
  window.addEventListener('comark-pads-updated', () => {
    if (splitEnabled && isDesktopSplitSupported()) scheduleSplitPreview(false);
  });

  if (splitPane) {
    ta.addEventListener('scroll', () => {
      if (splitEnabled && !splitPane.hidden) syncScrollRatio(ta, splitPane, 'editor');
    });
    splitPane.addEventListener('scroll', () => {
      if (splitEnabled && !splitPane.hidden) syncScrollRatio(splitPane, ta, 'preview');
    });
  }

  ta.addEventListener('input', () => {
    updateWikiAutocomplete(ta);
    scheduleSplitPreview(false);
  });

  ta.addEventListener('click', () => updateWikiAutocomplete(ta));
  ta.addEventListener('blur', () => {
    setTimeout(hideWikiAutocomplete, 120);
  });

  ta.addEventListener('keydown', (e) => {
    if (e.isComposing || e.keyCode === 229) return;

    if (wikiMatches.length > 0 && !$('#wiki-autocomplete')?.hidden) {
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        wikiIndex = (wikiIndex + 1) % wikiMatches.length;
        renderWikiAutocomplete();
        return;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        wikiIndex = (wikiIndex - 1 + wikiMatches.length) % wikiMatches.length;
        renderWikiAutocomplete();
        return;
      }
      if (e.key === 'Enter' || e.key === 'Tab') {
        e.preventDefault();
        applyWikiCandidate(wikiMatches[wikiIndex]);
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        hideWikiAutocomplete();
        return;
      }
    }

    if (ta.readOnly) return;

    const mod = e.ctrlKey || e.metaKey;
    if (mod && !e.altKey && !e.shiftKey && e.key.toLowerCase() === 'b') {
      e.preventDefault();
      applyToolbarAction('bold');
      return;
    }
    if (mod && e.shiftKey && !e.altKey && e.key.toLowerCase() === 'd') {
      e.preventDefault();
      duplicateSelectedLines(ta);
      return;
    }
    if (mod && !e.altKey && e.key === '/') {
      e.preventDefault();
      toggleTaskOrBullet(ta);
      return;
    }
    if (e.altKey && !mod && !e.shiftKey && (e.key === 'ArrowUp' || e.key === 'ArrowDown')) {
      e.preventDefault();
      handleMoveLines(ta, e.key === 'ArrowUp' ? -1 : 1);
      return;
    }
    if (e.key === 'Tab' && !mod && !e.altKey) {
      e.preventDefault();
      handleTabIndent(ta, e.shiftKey);
      return;
    }
    if (e.key === 'Enter' && !e.shiftKey && !mod && !e.altKey) {
      if (handleSmartEnter(ta)) e.preventDefault();
      return;
    }
    if (
      ta.selectionStart !== ta.selectionEnd &&
      !mod &&
      !e.altKey &&
      WRAP_KEY_PAIRS[e.key]
    ) {
      e.preventDefault();
      const [open, close] = WRAP_KEY_PAIRS[e.key];
      const { selectionStart: s, selectionEnd: end, value } = ta;
      const inner = value.slice(s, end);
      replaceEditorRange(ta, s, end, `${open}${inner}${close}`, s + open.length, s + open.length + inner.length);
    }
  });
}
