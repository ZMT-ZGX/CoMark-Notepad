/**
 * CoMark-Notepad — Presence module
 *
 * "Who's here / who's editing" chips in the header. The server only relays
 * presence frames (it stores nothing and runs no timeouts of its own): each
 * client announces its own state when it changes, answers `presence-request`
 * when anyone joins, and removal relies on the socket-close broadcast plus a
 * client-side staleness prune that self-heals missed closes.
 *
 * Deliberately NOT remote carets: a plain <textarea> cannot host caret
 * overlays, so presence shows an "editing now" pulse per peer instead.
 */

import { state, $ } from './core.js';

const SEND_THROTTLE_MS = 500; // min gap between outgoing presence frames
const IDLE_AFTER_MS = 5000; // no local input for this long → not "active"
const HEARTBEAT_INTERVAL_MS = 20000; // keep presence alive while idle
const PRUNE_AFTER_MS = 35000; // peer silent this long → dropped
const PRUNE_INTERVAL_MS = 10000;
const MAX_CHIPS = 8; // header space is finite; overflow collapses into +N

// wsId → { name, color, active, line, lastSeen }
const peers = new Map();

let myName = null;
let nameFetched = false;
let namePromise = null;
let lastSentAt = 0;
let lastSentActive = null;
let lastSentLine = null;
let lastLocalActivity = 0;
let timersStarted = false;

function getCurrentLine() {
  const ta = $('#text-input');
  if (!ta) return null;
  const pos = typeof ta.selectionStart === 'number' ? ta.selectionStart : 0;
  const slice = ta.value.slice(0, pos);
  let line = 1;
  for (let i = 0; i < slice.length; i++) if (slice.charCodeAt(i) === 10) line++;
  return line;
}

function jumpToLine(targetLine) {
  const ta = $('#text-input');
  if (!ta || !targetLine || targetLine < 1) return;
  const lines = ta.value.split('\n');
  const idx = Math.min(targetLine - 1, lines.length - 1);
  let offset = 0;
  for (let i = 0; i < idx; i++) offset += lines[i].length + 1;
  ta.focus();
  try {
    ta.setSelectionRange(offset, offset);
  } catch {}
  const lh = parseFloat(window.getComputedStyle(ta).lineHeight) || 24;
  ta.scrollTop = Math.max(0, idx * lh - ta.clientHeight * 0.3);
}

function colorFor(wsId) {
  const id = String(wsId ?? '');
  let hash = 0;
  for (let i = 0; i < id.length; i++) hash = (hash * 31 + id.charCodeAt(i)) | 0;
  return `hsl(${Math.abs(hash) % 360}, 62%, 50%)`;
}

async function ensureName() {
  if (nameFetched) return myName;
  if (namePromise) return namePromise;
  namePromise = (async () => {
    try {
      const { fetchMe } = await import('./server.js');
      const me = await fetchMe();
      const code = (me && me.code) || state.userCode || '';
      const raw = (me && me.displayName) || (code ? code.slice(0, 6) : '') || '';
      myName = raw.trim().slice(0, 40) || null;
      nameFetched = true;
    } catch {
      myName = state.userCode ? String(state.userCode).slice(0, 6) : null;
    } finally {
      namePromise = null;
    }
    return myName;
  })();
  return namePromise;
}

function sendPresence(force = false) {
  const ws = state.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  const now = Date.now();
  const active = now - lastLocalActivity < IDLE_AFTER_MS;
  const line = getCurrentLine();
  if (!force) {
    if (now - lastSentAt < SEND_THROTTLE_MS) return;
    if (active === lastSentActive && line === lastSentLine) return;
  }
  lastSentAt = now;
  lastSentActive = active;
  lastSentLine = line;
  void ensureName().then(() => {
    if (state.ws !== ws || ws.readyState !== WebSocket.OPEN) return;
    try {
      const payload = { type: 'presence', active };
      if (myName) payload.name = myName;
      if (typeof line === 'number' && line >= 1) payload.line = line;
      ws.send(JSON.stringify(payload));
    } catch {}
  });
}

function render() {
  const list = $('#presence-list');
  if (!list) return;
  const now = Date.now();
  for (const [wsId, peer] of peers) {
    if (now - peer.lastSeen > PRUNE_AFTER_MS) peers.delete(wsId);
  }
  const shown = Array.from(peers.values()).slice(0, MAX_CHIPS);
  const overflow = peers.size - shown.length;
  list.textContent = '';
  for (const peer of shown) {
    const chip = document.createElement(peer.line ? 'button' : 'span');
    if (peer.line) chip.type = 'button';
    chip.className = `presence-chip${peer.active ? ' active' : ''}${peer.line ? ' is-jumpable' : ''}`;
    const lineSuffix = peer.line ? ` · 第 ${peer.line} 行` : '';
    chip.title = `${peer.name}${peer.active ? '（正在编辑' : '（在线'}${lineSuffix}）${peer.line ? '，点击跳转' : ''}`;
    const dot = document.createElement('span');
    dot.className = 'presence-dot';
    dot.style.background = peer.color;
    chip.appendChild(dot);
    const label = document.createElement('span');
    label.className = 'presence-name';
    label.textContent = peer.name;
    chip.appendChild(label);
    if (peer.line) {
      const lineBadge = document.createElement('span');
      lineBadge.className = 'presence-line';
      lineBadge.textContent = `L${peer.line}`;
      chip.appendChild(lineBadge);
      chip.addEventListener('click', () => jumpToLine(peer.line));
    }
    list.appendChild(chip);
  }
  if (overflow > 0) {
    const more = document.createElement('span');
    more.className = 'presence-chip';
    more.title = `还有 ${overflow} 人`;
    more.textContent = `+${overflow}`;
    list.appendChild(more);
  }
}

function noteLocalActivity() {
  lastLocalActivity = Date.now();
  sendPresence();
}

function noteCursorActivity() {
  sendPresence();
}

export function handlePresenceMessage(msg) {
  if (msg.wsId == null) return;
  if (msg.gone) {
    peers.delete(msg.wsId);
  } else {
    peers.set(msg.wsId, {
      name: (typeof msg.name === 'string' && msg.name) || `用户${String(msg.wsId).slice(-4)}`,
      color: colorFor(msg.wsId),
      active: !!msg.active,
      line: typeof msg.line === 'number' && msg.line >= 1 ? msg.line : null,
      lastSeen: Date.now(),
    });
  }
  render();
}

export function handlePresenceRequest() {
  sendPresence(true);
}

export function resetPresence() {
  peers.clear();
  lastSentActive = null;
  lastSentLine = null;
  render();
}

export function refreshPresenceName() {
  nameFetched = false;
  namePromise = null;
  sendPresence(true);
}

export function initPresence() {
  const ta = $('#text-input');
  if (ta) {
    ta.addEventListener('input', noteLocalActivity);
    ta.addEventListener('keyup', noteCursorActivity);
    ta.addEventListener('mouseup', noteCursorActivity);
  }
  if (!timersStarted) {
    timersStarted = true;
    // Idle transition + 20s heartbeat to avoid false stale pruning while idle.
    setInterval(() => {
      const now = Date.now();
      if (now - lastSentAt >= HEARTBEAT_INTERVAL_MS) sendPresence(true);
      else if (now - lastLocalActivity >= IDLE_AFTER_MS) sendPresence();
    }, 2000);
    // Staleness prune for peers whose close frame never arrived.
    setInterval(render, PRUNE_INTERVAL_MS);
  }
}
