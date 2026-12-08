/**
 * CoMark-Notepad — WebSocket module
 *
 * Manages the WebSocket connection lifecycle, message dispatch,
 * automatic reconnection, and inactivity-based heartbeat.
 *
 * Other UI features that were historically in this file (preview, QR,
 * export, beforeunload) have been extracted to their own modules in
 * public/js/. Callers import them from their dedicated modules directly.
 */

import { state, $, showToast, getPadToken, getPadSync, findPad, upsertLocalFile, removeLocalFile, refreshConvertibleExts } from './core.js';
import { refreshPads, loadPadContent, handleUnavailablePad } from './pads.js';
import { addFileToList, removeFileFromList, updateFilesEmpty } from './files.js';
import { showUnlockModal } from './modals.js';
import { applyRemoteText, applyRemotePatch, applyPatchNack, flushPatchQueue, showOfflineBanner, hideOfflineBanner, ackInflight, requeueInflight } from './text-sync.js';
import { fetchMe, registerUser, loadConvertCapabilities } from './server.js';
import { handleWriteDenied } from './write-access.js';
import { handlePresenceMessage, handlePresenceRequest, resetPresence } from './presence.js';

let countdownInterval = null;
let reconnectWasOffline = false;

function stopReconnectCountdown() {
  if (countdownInterval) {
    clearInterval(countdownInterval);
    countdownInterval = null;
  }
  const btn = $('#reconnect-now');
  if (btn) btn.hidden = true;
}

function startReconnectCountdown(delayMs) {
  showOfflineBanner();
  reconnectWasOffline = true;
  const btn = $('#reconnect-now');
  const text = $('#offline-banner-text');
  const deadline = Date.now() + delayMs;
  const tick = () => {
    const left = Math.max(0, Math.ceil((deadline - Date.now()) / 1000));
    if (text) text.textContent = `连接已断开，${left}s 后重连…`;
    $('#status').title = `Disconnected — retrying in ${left}s`;
  };
  stopReconnectCountdown();
  if (btn) btn.hidden = false;
  tick();
  countdownInterval = setInterval(tick, 1000);
}

export function reconnectNow() {
  stopReconnectCountdown();
  if (state.reconnectTimer) {
    clearTimeout(state.reconnectTimer);
    state.reconnectTimer = null;
  }
  connectWS();
}

// --- Identity (kept here because it touches state init + pads + ws) ---

export async function initIdentity() {
  try { state.userCode = sessionStorage.getItem('userCode') || null; } catch {}
  try {
    const data = await fetchMe();
    if (data) {
      state.userCode = data.code;
    } else {
      const regData = await registerUser();
      if (regData) state.userCode = regData.code;
    }
  } catch (e) {
    console.warn('Identity init failed:', e);
  }
  if (state.userCode) {
    try { sessionStorage.setItem('userCode', state.userCode); } catch {}
  }
}

export async function loadConvertCapabilitiesUI() {
  const data = await loadConvertCapabilities();
  if (!data) return;
  if (Array.isArray(data.extensions)) {
    state.convertCapabilities.extensions = data.extensions;
    refreshConvertibleExts();
  }
  if (typeof data.maxBytes === 'number') state.convertCapabilities.maxBytes = data.maxBytes;
  if (typeof data.timeoutMs === 'number') state.convertCapabilities.timeoutMs = data.timeoutMs;
  if (data.features && typeof data.features === 'object') state.convertCapabilities.features = data.features;
}

// --- WebSocket connection ---

export function connectWS() {
  if (state.reconnectTimer) {
    clearTimeout(state.reconnectTimer);
    state.reconnectTimer = null;
  }
  if (state.ws) {
    const oldWs = state.ws;
    oldWs._stopped = true;
    state.ws = null;
    try { oldWs.close(); } catch {}
  }

  const targetPadId = state.currentPadId;
  if (targetPadId == null || !findPad(targetPadId)) return;

  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const padToken = getPadToken(targetPadId);
  const params = new URLSearchParams({ pad: String(targetPadId) });
  const newWs = new WebSocket(`${proto}//${location.host}/?${params}`);
  newWs.padId = targetPadId; // remember which pad this socket belongs to
  newWs._stopped = false;
  state.ws = newWs;

  newWs.onopen = () => {
    if (state.ws !== newWs || newWs._stopped) return;
    // Send padToken as first message instead of URL param to avoid log exposure
    if (padToken) newWs.send(JSON.stringify({ type: 'auth', padToken }));
    state.reconnectAttempts = 0;
    $('#status').className = 'status online';
    $('#status').title = 'Connected';
    stopReconnectCountdown();
    // Do NOT announce recovery or flush queue before `hello` proves auth succeeded.
  };

  newWs.onmessage = (e) => {
    if (state.ws !== newWs || newWs._stopped) return;
    let msg;
    try { msg = JSON.parse(e.data); } catch { console.warn('Malformed WebSocket message:', e.data); return; }
    const socketPadId = newWs.padId;
    switch (msg.type) {
      case 'hello': {
        state.wsId = msg.wsId;
        if (reconnectWasOffline) {
          reconnectWasOffline = false;
          hideOfflineBanner();
          const bannerText = $('#offline-banner-text');
          if (bannerText) bannerText.textContent = '网络已断开，正在本地保存...';
          showToast('已恢复同步', 'success');
        }
        // Auth confirmed: safe to flush the offline queue for socketPadId.
        const helloSync = getPadSync(socketPadId);
        const hasPending = state.getPatchQueue(socketPadId).length > 0
          || !!helloSync.inflight
          || (helloSync.pendingTarget !== null && helloSync.pendingTarget !== helloSync.lastSyncedText);
        if (hasPending) flushPatchQueue(socketPadId);
        else if (socketPadId === state.currentPadId) loadPadContent();
        break;
      }
      case 'patch-ack':
        if (typeof msg.seq === 'number') {
          ackInflight(msg.seq, socketPadId, msg.textVersion, msg.rebased ? msg.text : null);
        }
        break;
      case 'patch-nack':
        if (msg.padId === socketPadId) {
          applyPatchNack(msg.text, msg.textVersion, socketPadId, msg.reason);
        }
        break;
      case 'patch':
        if (msg.padId === state.currentPadId && msg.senderId !== state.wsId) {
          applyRemotePatch(msg.data, msg.textVersion, state.currentPadId, msg.operationId);
        }
        break;
      case 'text-update':
        if (msg.padId === state.currentPadId) applyRemoteText(msg.text, msg.textVersion, state.currentPadId, true);
        break;
      case 'file-added':
        upsertLocalFile(msg.file);
        if (msg.padId === state.currentPadId) { addFileToList(msg.file, true); updateFilesEmpty(); }
        break;
      case 'file-deleted':
        removeLocalFile(msg.fileId);
        if (msg.padId === state.currentPadId) removeFileFromList(msg.fileId);
        break;
      case 'online-count':
        if (msg.padId === state.currentPadId) $('#online-count').textContent = msg.count;
        break;
      case 'presence':
        if (msg.padId === state.currentPadId) handlePresenceMessage(msg);
        break;
      case 'presence-request':
        handlePresenceRequest();
        break;
      case 'write-denied':
        // Server says this socket no longer holds write access (grant expired
        // or was revoked mid-session). Flip the editor to read-only and prompt
        // for a passphrase.
        handleWriteDenied();
        break;
      case 'pad-created':
      case 'pad-updated':
        refreshPads();
        break;
      case 'pad-deleted':
        if (msg.padId === state.currentPadId) void handleUnavailablePad(msg.padId);
        else refreshPads();
        break;
      case 'pad-restored':
        // A pad came back from the trash (possibly restored by a peer):
        // re-fetch state so it reappears in the tab bar.
        refreshPads();
        showToast(`Pad #${msg.pad?.id ?? ''} 已从回收站恢复`);
        break;
    }
  };

  newWs.onclose = (e) => {
    if (state.ws !== newWs || newWs._stopped) return;
    // Fold any in-flight / unsent edits back into the offline queue for THIS
    // socket's pad before reconnecting.
    try { requeueInflight(newWs.padId); } catch {}
    resetPresence();
    $('#status').className = 'status offline';
    $('#status').title = 'Disconnected - reconnecting...';
    $('#online-count').textContent = '0';
    state.wsId = null;
    if (e.code === 4400) {
      newWs._stopped = true;
      showToast('Connection rejected by server', 'error');
      return;
    }
    if (e.code === 4403) {
      newWs._stopped = true;
      if (!$('#unlock-modal').hidden) return;
      showUnlockModal(newWs.padId);
      return;
    }
    if (e.code === 4401) {
      newWs._stopped = true;
      showToast('No access to this pad', 'error');
      void handleUnavailablePad(newWs.padId);
      return;
    }
    if (e.code === 4404) {
      newWs._stopped = true;
      showToast('该 Pad 已被移到回收站或不存在', 'error');
      void handleUnavailablePad(newWs.padId);
      return;
    }
    if (e.code === 4405) {
      newWs._stopped = true;
      // Write access required / expired — prompt for a passphrase, do not
      // auto-reconnect (the reconnect loop would just hit the same gate).
      handleWriteDenied();
      return;
    }
    if (e.code === 1013) {
      showToast('Server busy, retrying in 30s...');
      state.reconnectAttempts = Math.max(state.reconnectAttempts, 5);
    }
    const delay = Math.min(2000 * Math.pow(2, state.reconnectAttempts), 30000);
    state.reconnectAttempts++;
    startReconnectCountdown(delay);
    state.reconnectTimer = setTimeout(connectWS, delay);
  };

  newWs.onerror = () => {
    if (!newWs._stopped) {
      try { newWs.close(); } catch {}
    }
  };
}
