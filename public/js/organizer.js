/**
 * CoMark-Notepad — 信息组织抽屉（分组 / 标签筛选 / 置顶 / 反向链接）
 */

import { state, $, findPad, getPadToken } from './core.js';
import { switchPad, showPadMetaModal, togglePinPad } from './pads.js';
import { searchPadsApi } from './server.js';

const bodyPreviewCache = new Map();
let activeTagFilter = null;
let backlinkAbort = null;

function isLocked(pad) {
  return Boolean(pad.hasPassword && !getPadToken(pad.id));
}

function escapeRegExp(str) {
  return str.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function recordPadBody(padId, text) {
  if (padId == null || typeof text !== 'string') return;
  const pad = findPad(padId);
  if (pad && isLocked(pad)) {
    bodyPreviewCache.delete(padId);
    return;
  }
  bodyPreviewCache.set(padId, text);
}

export function isOrganizerOpen() {
  const drawer = $('#organizer-drawer');
  return Boolean(drawer && !drawer.hidden);
}

export function openOrganizer() {
  const drawer = $('#organizer-drawer');
  if (!drawer) return;
  drawer.hidden = false;
  $('#organizer-btn')?.setAttribute('aria-expanded', 'true');
  renderOrganizer();
  void refreshBacklinks();
  $('#organizer-filter')?.focus();
}

export function closeOrganizer() {
  const drawer = $('#organizer-drawer');
  if (!drawer || drawer.hidden) return;
  drawer.hidden = true;
  if (backlinkAbort) {
    backlinkAbort.abort();
    backlinkAbort = null;
  }
  $('#organizer-btn')?.setAttribute('aria-expanded', 'false');
}

export function toggleOrganizer() {
  if (isOrganizerOpen()) closeOrganizer();
  else openOrganizer();
}

function buildTagChips() {
  const bar = $('#organizer-tags');
  if (!bar) return;
  const counts = new Map();
  for (const pad of state.pads) {
    if (isLocked(pad)) continue;
    for (const tag of pad.tags || []) {
      const lower = tag.toLowerCase();
      const entry = counts.get(lower) || { label: tag, count: 0 };
      entry.count += 1;
      counts.set(lower, entry);
    }
  }
  if (activeTagFilter && !counts.has(activeTagFilter)) activeTagFilter = null;
  bar.replaceChildren();
  bar.hidden = counts.size === 0;
  if (counts.size === 0) return;

  const sorted = [...counts.entries()].sort((a, b) => b[1].count - a[1].count || a[1].label.localeCompare(b[1].label));
  for (const [key, info] of sorted) {
    const chip = document.createElement('button');
    chip.type = 'button';
    chip.className = 'organizer-tag-chip' + (activeTagFilter === key ? ' is-active' : '');
    chip.textContent = `#${info.label} (${info.count})`;
    chip.addEventListener('click', () => {
      activeTagFilter = activeTagFilter === key ? null : key;
      renderOrganizer();
    });
    bar.appendChild(chip);
  }
}

function matchesFilter(pad, query) {
  if (activeTagFilter) {
    if (isLocked(pad)) return false;
    const hasTag = (pad.tags || []).some((t) => t.toLowerCase() === activeTagFilter);
    if (!hasTag) return false;
  }
  if (!query) return true;
  if (String(pad.id).includes(query)) return true;
  if (isLocked(pad)) return false;
  const hay = [pad.title || '', pad.folder || '', ...(pad.tags || [])].join(' ').toLowerCase();
  return hay.includes(query);
}

function createPadRow(pad) {
  const locked = isLocked(pad);
  const row = document.createElement('div');
  row.className = 'organizer-item' + (pad.id === state.currentPadId ? ' is-current' : '');

  const mainBtn = document.createElement('button');
  mainBtn.type = 'button';
  mainBtn.className = 'organizer-item-main';
  mainBtn.dataset.padId = String(pad.id);

  const titleEl = document.createElement('div');
  titleEl.className = 'organizer-item-title';
  titleEl.textContent = locked ? `🔒 手记 ${pad.id}` : pad.title || `手记 ${pad.id}`;
  mainBtn.appendChild(titleEl);

  if (!locked && Array.isArray(pad.tags) && pad.tags.length > 0) {
    const tagsEl = document.createElement('div');
    tagsEl.className = 'organizer-item-tags';
    for (const tag of pad.tags.slice(0, 3)) {
      const span = document.createElement('span');
      span.className = 'organizer-badge';
      span.textContent = `#${tag}`;
      tagsEl.appendChild(span);
    }
    if (pad.tags.length > 3) {
      const more = document.createElement('span');
      more.className = 'organizer-badge is-more';
      more.textContent = `+${pad.tags.length - 3}`;
      tagsEl.appendChild(more);
    }
    mainBtn.appendChild(tagsEl);
  }

  mainBtn.addEventListener('click', async () => {
    await switchPad(pad.id);
    if (window.innerWidth <= 900) closeOrganizer();
  });
  row.appendChild(mainBtn);

  if (!locked) {
    const actions = document.createElement('div');
    actions.className = 'organizer-item-actions';

    const pinBtn = document.createElement('button');
    pinBtn.type = 'button';
    pinBtn.className = 'organizer-mini-btn' + (pad.pinned ? ' is-pinned' : '');
    pinBtn.title = pad.pinned ? '取消置顶' : '置顶手记';
    pinBtn.setAttribute('aria-label', pinBtn.title);
    pinBtn.textContent = pad.pinned ? '★' : '☆';
    pinBtn.addEventListener('click', (e) => {
      e.stopPropagation();
      void togglePinPad(pad.id);
    });

    const metaBtn = document.createElement('button');
    metaBtn.type = 'button';
    metaBtn.className = 'organizer-mini-btn';
    metaBtn.title = '分组与标签';
    metaBtn.setAttribute('aria-label', '分组与标签');
    metaBtn.textContent = '⋯';
    metaBtn.addEventListener('click', (e) => {
      e.stopPropagation();
      showPadMetaModal(pad.id);
    });

    actions.append(pinBtn, metaBtn);
    row.appendChild(actions);
  }

  return row;
}

function appendGroup(container, title, pads) {
  if (pads.length === 0) return;
  const group = document.createElement('section');
  group.className = 'organizer-group';
  const heading = document.createElement('h4');
  heading.className = 'organizer-group-title';
  heading.textContent = `${title} (${pads.length})`;
  group.appendChild(heading);
  for (const pad of pads) {
    group.appendChild(createPadRow(pad));
  }
  container.appendChild(group);
}

export function renderOrganizer() {
  if (!isOrganizerOpen()) return;
  buildTagChips();
  const list = $('#organizer-list');
  if (!list) return;
  const query = ($('#organizer-filter')?.value || '').trim().toLowerCase();
  const matched = state.pads.filter((p) => matchesFilter(p, query));
  list.replaceChildren();
  if (matched.length === 0) {
    const empty = document.createElement('div');
    empty.className = 'organizer-empty';
    empty.textContent = '没有符合条件的手记';
    list.appendChild(empty);
    return;
  }

  const pinned = [];
  const folders = new Map();
  const ungrouped = [];
  const lockedPads = [];

  for (const pad of matched) {
    if (isLocked(pad)) {
      lockedPads.push(pad);
      continue;
    }
    if (pad.pinned) pinned.push(pad);
    if (pad.folder) {
      const arr = folders.get(pad.folder) || [];
      arr.push(pad);
      folders.set(pad.folder, arr);
    } else if (!pad.pinned) {
      ungrouped.push(pad);
    }
  }

  appendGroup(list, '置顶', pinned);
  for (const folderName of [...folders.keys()].sort((a, b) => a.localeCompare(b))) {
    appendGroup(list, folderName, folders.get(folderName));
  }
  appendGroup(list, '未分组', ungrouped);
  appendGroup(list, '已加锁', lockedPads);
}

async function refreshBacklinks() {
  const container = $('#organizer-backlinks');
  if (!container || !isOrganizerOpen()) return;
  const current = findPad(state.currentPadId);
  container.replaceChildren();

  const heading = document.createElement('h4');
  heading.className = 'organizer-group-title';
  heading.textContent = '反向链接';
  container.appendChild(heading);

  if (!current || isLocked(current)) {
    const note = document.createElement('div');
    note.className = 'organizer-empty';
    note.textContent = current ? '已加锁手记不显示反向链接' : '暂无可用手记';
    container.appendChild(note);
    return;
  }

  const targets = [`#${current.id}`, String(current.id)];
  if (current.title) targets.push(current.title);
  if (current.explicitTitle && current.explicitTitle !== current.title) {
    targets.push(current.explicitTitle);
  }
  const linkRe = new RegExp(`\\[\\[\\s*(?:${targets.map(escapeRegExp).join('|')})\\s*\\]\\]`, 'i');

  const hitIds = new Set();
  for (const [id, text] of bodyPreviewCache.entries()) {
    if (id === current.id) continue;
    const peer = findPad(id);
    if (!peer || isLocked(peer)) continue;
    if (linkRe.test(text)) hitIds.add(id);
  }

  if (backlinkAbort) backlinkAbort.abort();
  const controller = new AbortController();
  backlinkAbort = controller;
  const queries = [`[[#${current.id}]]`];
  if (current.title) queries.push(`[[${current.title}]]`);

  try {
    const responses = await Promise.all(
      queries.map((q) => searchPadsApi(q, controller.signal).catch(() => ({ results: [] })))
    );
    if (
      controller.signal.aborted ||
      backlinkAbort !== controller ||
      !isOrganizerOpen() ||
      state.currentPadId !== current.id
    ) {
      return;
    }
    for (const data of responses) {
      for (const r of data.results || []) {
        if (r.id === current.id) continue;
        const peer = findPad(r.id);
        if (peer && !isLocked(peer)) hitIds.add(r.id);
      }
    }
  } catch {}

  if (hitIds.size === 0) {
    const empty = document.createElement('div');
    empty.className = 'organizer-empty';
    empty.textContent = '暂无手记通过 [[...]] 引用当前手记';
    container.appendChild(empty);
    return;
  }

  for (const id of [...hitIds].sort((a, b) => a - b)) {
    const peer = findPad(id);
    if (!peer) continue;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'organizer-backlink-item';
    btn.textContent = peer.title ? `${peer.title} (#${peer.id})` : `手记 #${peer.id}`;
    btn.addEventListener('click', async () => {
      await switchPad(peer.id);
      if (window.innerWidth <= 900) closeOrganizer();
    });
    container.appendChild(btn);
  }
}

export function initOrganizer() {
  const btn = $('#organizer-btn');
  const closeBtn = $('#organizer-close');
  const filterInput = $('#organizer-filter');
  if (btn) btn.addEventListener('click', toggleOrganizer);
  if (closeBtn) closeBtn.addEventListener('click', closeOrganizer);
  if (filterInput) filterInput.addEventListener('input', renderOrganizer);

  window.addEventListener('comark-pads-updated', () => {
    for (const id of bodyPreviewCache.keys()) {
      const pad = findPad(id);
      if (!pad || isLocked(pad)) bodyPreviewCache.delete(id);
    }
    if (isOrganizerOpen()) {
      renderOrganizer();
      void refreshBacklinks();
    }
  });

  window.addEventListener('comark-pad-body', (e) => {
    const detail = e.detail;
    if (!detail) return;
    recordPadBody(detail.padId, detail.text);
  });
}
