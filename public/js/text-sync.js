/**
 * CoMark-Notepad — Text Sync module
 *
 * Patch-based sync over WebSocket. Falls back to HTTP on WS unavailable.
 *
 * Sync model is per-pad and serialized: each pad has exactly ONE confirmed
 * shadow (`lastSyncedText`), at most ONE in-flight operation (a WS patch or an
 * HTTP write), and a `pendingTarget` text we intend to reach. Sending a second
 * patch before the first is acknowledged is forbidden — newer edits are folded
 * into `pendingTarget` and re-diffed once the in-flight op is confirmed. This
 * prevents duplicate/garbled bodies from parallel un-ACKed patches (P1 #1) and
 * keeps each pad's reliable-delivery state isolated (P1 #3).
 */

import { state, $, showToast, getPadSync, getPadToken, findPad, MAX_FILE_SIZE, saveOfflinePadBody } from './core.js';
import { updateTextStats, scheduleTextStats, isInlineImageType, uploadPadAttachment } from './files.js';
import { updatePadText } from './server.js';
import { loadPadContent, updateCurrentPadTitle } from './pads.js';
import { isReadOnly } from './write-access.js';

const textarea = () => $('#text-input');

// Keep the operation namespace stable across reconnects in this browser
// session. sessionStorage is deliberately used instead of localStorage so
// separate tabs/clients created from the same auth state cannot share IDs.
let clientInstanceId = null;
try {
  clientInstanceId = sessionStorage.getItem('comark-sync-client-id');
  if (!clientInstanceId) {
    clientInstanceId = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
    sessionStorage.setItem('comark-sync-client-id', clientInstanceId);
  }
} catch {
  clientInstanceId = `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

// Monotonic sequence for WS patches (used to match ACKs).
let patchSeq = 0;

// Reuse a single diff-match-patch instance instead of constructing one per
// send/receive. Returns null when the vendored library is unavailable so
// callers can bail out safely.
let dmpInstance = null;
function getDmp() {
  if (typeof window.diff_match_patch !== 'function') return null;
  if (!dmpInstance) dmpInstance = new window.diff_match_patch();
  return dmpInstance;
}

// Rebase the latest local target onto an authoritative snapshot. For a
// WebSocket operation, use the text captured before that operation as the
// patch base so a remote edit arriving before our ACK cannot erase it.
function mergePendingTarget(authoritativeText, sync) {
  const inflight = sync.inflight;
  const target = sync.pendingTarget ?? (inflight?.kind === 'ws' ? inflight.sentText : null);
  const base = inflight?.kind === 'ws' ? inflight.baseText : sync.lastSyncedText;
  if (target == null || target === base) return authoritativeText;
  const dmp = getDmp();
  if (!dmp) return target;
  const localPatches = dmp.patch_make(base, target);
  const [merged, results] = dmp.patch_apply(localPatches, authoritativeText);
  return results.every(Boolean) ? merged : target;
}

function rememberOperation(sync, operationId) {
  if (!operationId) return;
  sync.seenOperations.add(operationId);
  while (sync.seenOperations.size > 10000) {
    const oldest = sync.seenOperations.values().next().value;
    if (!oldest) break;
    sync.seenOperations.delete(oldest);
  }
}

// --- Caret preservation & IME safety ---

// True while an IME composition (Chinese / Japanese / Korean input) is in
// progress. Assigning `textarea.value` mid-composition aborts the composition
// and throws away the word being typed, so remote bodies are parked and
// rebased onto the editor at `compositionend` instead. Sends are suspended for
// the same window: a patch built mid-composition carries a base version the
// server has already moved past, and the nack's HTTP retry would then overwrite
// the very remote edit we were trying to merge.
let composing = false;
let compositionTimer = null;

export function cancelComposition() {
  clearTimeout(compositionTimer);
  compositionTimer = null;
  composing = false;
}

// Adopt whatever server body was parked during the composition, rebase the
// committed local text onto it, and resume sending.
function endComposition() {
  clearTimeout(compositionTimer);
  compositionTimer = null;
  if (!composing) return;
  composing = false;
  const padId = state.currentPadId;
  if (padId == null || !findPad(padId)) return;
  // The committing `input` event has already fired (the listener below defers
  // this call by a tick for exactly that reason), so the textarea holds the
  // final local text and it is safe to make it the pending target.
  getPadSync(padId).pendingTarget = textarea().value;
  applyPendingRemoteText(padId);
  for (const insert of deferredImagePastes.splice(0)) insert();
  sendText();
}

// Map a caret offset in `oldText` onto the equivalent offset in `newText` by
// walking the diff: text deleted before the caret pulls it back, text inserted
// before it pushes it forward. This is required because assigning
// `textarea.value` resets the caret to the end of the document — without it
// every remote keystroke would yank the local cursor away.
function mapCaret(oldText, newText, caret) {
  if (oldText === newText) return Math.min(caret, newText.length);
  const dmp = getDmp();
  if (!dmp) return Math.min(caret, newText.length);
  // Trim the shared prefix/suffix first. The overwhelmingly common case is a
  // remote edit far away from the caret, which then resolves arithmetically
  // without paying for a full diff of the whole document.
  let start = 0;
  const maxStart = Math.min(oldText.length, newText.length);
  while (start < maxStart && oldText.charCodeAt(start) === newText.charCodeAt(start)) start++;
  let endOld = oldText.length;
  let endNew = newText.length;
  while (
    endOld > start &&
    endNew > start &&
    oldText.charCodeAt(endOld - 1) === newText.charCodeAt(endNew - 1)
  ) {
    endOld--;
    endNew--;
  }
  if (caret <= start) return caret; // the edit is entirely after the caret
  if (caret >= endOld) return newText.length - (oldText.length - caret); // entirely before it
  let oldPos = start;
  let newPos = start;
  const diffs = dmp.diff_main(oldText.slice(start, endOld), newText.slice(start, endNew));
  for (const [op, text] of diffs) {
    const len = text.length;
    if (op === 0) {
      if (oldPos + len >= caret) return Math.min(newPos + (caret - oldPos), newText.length);
      oldPos += len;
      newPos += len;
    } else if (op === -1) {
      if (oldPos + len >= caret) return Math.min(newPos, newText.length);
      oldPos += len;
    } else {
      newPos += len;
    }
  }
  return Math.min(newPos, newText.length);
}

// Replace the editor contents while keeping the selection anchored to the same
// logical place in the document.
export function setEditorText(ta, nextText) {
  if (ta.value === nextText) return;
  const isFocused = document.activeElement === ta;
  const scrollTop = ta.scrollTop;
  const scrollLeft = ta.scrollLeft;
  const dir = ta.selectionDirection;
  const start = mapCaret(ta.value, nextText, ta.selectionStart);
  const end = mapCaret(ta.value, nextText, ta.selectionEnd);
  ta.value = nextText;
  if (isFocused) {
    try {
      ta.setSelectionRange(start, end, dir);
    } catch {
      /* selection is unavailable for this element type */
    }
  }
  ta.scrollTop = scrollTop;
  ta.scrollLeft = scrollLeft;
  updateCurrentPadTitle(ta.value, state.currentPadId);
  if (state.currentPadId != null) {
    window.dispatchEvent(
      new CustomEvent('comark-pad-body', { detail: { padId: state.currentPadId, text: ta.value } })
    );
  }
}

// --- Reliable delivery primitives (per-pad) ---

const WS_PATCH_MAX_CHARS = 180_000;

// Send one WS patch and mark it as the single in-flight op for this pad.
function sendPatchOverWs(patchText, sentText, padId, sync, operationId = null, baseVersionOverride = null) {
  const ws = state.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN || ws.padId !== padId) return false;
  if (patchText.length > WS_PATCH_MAX_CHARS) return false;
  const seq = ++patchSeq;
  const opId = operationId || `${clientInstanceId}:${padId}:${seq}`;
  const baseVersion = typeof baseVersionOverride === 'number' ? baseVersionOverride : sync.textVersion;
  try {
    ws.send(JSON.stringify({
      type: 'patch',
      padId,
      data: patchText,
      seq,
      operationId: opId,
      baseVersion,
    }));
    sync.inflight = {
      kind: 'ws',
      seq,
      operationId: opId,
      patchText,
      sentText,
      baseText: sync.lastSyncedText,
      baseVersion,
    };
    return true;
  } catch {
    return false;
  }
}

// Server confirmed the in-flight WS patch: advance the confirmed shadow, clear
// in-flight, and pump the pipeline for any newer local edits (P1 #1).
//
// The ack carries no body. The server applies a patch only when the client's
// baseVersion matches its current textVersion, so a positive ack means the
// server body is now byte-identical to the text this client already sent —
// echoing that body back would serialize the whole document twice per
// keystroke (once in the broadcast, once in the ack) for zero information.
export function ackInflight(
  seq,
  padId = state.currentPadId,
  authoritativeVersion = null,
  rebasedText = null
) {
  const sync = getPadSync(padId);
  if (!sync.inflight || sync.inflight.kind !== 'ws' || sync.inflight.seq !== seq) return;
  const inflight = sync.inflight;
  const ackVersion = typeof authoritativeVersion === 'number' ? authoritativeVersion : null;
  const isStaleAck = ackVersion !== null && ackVersion < sync.textVersion;
  sync.consecutiveNacks = 0;
  clearTimeout(sync.nackRetryTimer);
  sync.nackRetryTimer = null;

  if (!isStaleAck) {
    if (typeof rebasedText === 'string') {
      const currentTarget = sync.pendingTarget
        ?? (padId === state.currentPadId ? textarea().value : inflight.sentText);
      const hasNewerLocal = currentTarget !== inflight.sentText;
      let merged = rebasedText;
      const dmp = getDmp();
      if (dmp && hasNewerLocal) {
        try {
          const delta = dmp.patch_make(inflight.sentText, currentTarget);
          const [applied, results] = dmp.patch_apply(delta, rebasedText);
          if (Array.isArray(results) && results.every(Boolean)) merged = applied;
          else merged = currentTarget;
        } catch {
          merged = currentTarget;
        }
      }
      sync.lastSyncedText = rebasedText;
      if (ackVersion !== null) sync.textVersion = Math.max(sync.textVersion, ackVersion);
      saveOfflinePadBody(padId, sync.lastSyncedText, sync.textVersion);
      if (composing && padId === state.currentPadId && document.activeElement === textarea()) {
        sync.pendingRemoteOps.push({
          kind: 'text',
          text: rebasedText,
          version: sync.textVersion,
          force: true,
        });
      } else {
        if (padId === state.currentPadId) {
          setEditorText(textarea(), merged);
          updateTextStats();
        }
        sync.pendingTarget = hasNewerLocal ? merged : rebasedText;
      }
    } else {
      sync.lastSyncedText = inflight.sentText;
      if (ackVersion !== null) sync.textVersion = Math.max(sync.textVersion, ackVersion);
      saveOfflinePadBody(padId, sync.lastSyncedText, sync.textVersion);
    }
  }
  sync.inflight = null;
  pump(padId);
}

// Fold the in-flight op's intended text (or current textarea) back into the
// offline queue against the confirmed shadow, so a dropped connection can't
// lose local typing. Called on disconnect and on pad switch (P1 #3).
export function requeueInflight(padId = state.currentPadId) {
  if (padId == null) return;
  const sync = getPadSync(padId);
  clearTimeout(sync.nackRetryTimer);
  sync.nackRetryTimer = null;
  sync.consecutiveNacks = 0;
  const q = state.getPatchQueue(padId);
  const inflight = sync.inflight;
  if (!inflight && sync.pendingTarget == null && q.length === 0) return;
  const ta = textarea();
  const queuedTarget = q.length > 0 && typeof q[q.length - 1] !== 'string' ? q[q.length - 1].sentText : null;
  const fallbackTarget = padId === state.currentPadId ? ta.value : sync.lastSyncedText;
  const target = sync.pendingTarget ?? inflight?.sentText ?? queuedTarget ?? fallbackTarget;
  const hadQueuedItem = q.length > 0;
  // Start from a clean slate: anything previously queued is now folded into
  // `target`, so keeping it would double-apply those edits.
  q.length = 0;
  state.setPatchQueue(q, padId);
  const canRetrySameOperation = inflight?.kind === 'ws' && inflight.sentText === target && !hadQueuedItem;
  enqueuePatch(padId, sync, target, canRetrySameOperation ? inflight.operationId : null, false);
  sync.inflight = null;
  sync.pendingTarget = null;
}

// Drive the send pipeline for one pad. Only does work when there is no
// in-flight op. Flushes the oldest offline-queue item first, then sends any
// new local edits (shadow → current textarea). Sends exactly ONE op and then
// returns; the ACK handler re-pumps to continue.
function pump(padId = state.currentPadId) {
  // Suspend sends for the duration of an IME composition: the patch would be
  // diffed against a shadow the server has already moved past, and the nack's
  // HTTP retry would clobber the remote edit. endComposition() re-drives this.
  if (composing) return;
  const sync = getPadSync(padId);
  if (sync.inflight) return; // one in-flight at a time (P1 #1)
  const ws = state.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN || ws.padId !== padId) return;

  // 1) Flush the oldest offline-queue item first (older edits precede new).
  const q = state.getPatchQueue(padId);
  if (q.length > 0) {
    const item = q[0];
    const patchText = typeof item === 'string' ? item : item.patchText;
    const sentText = typeof item === 'string' ? sync.lastSyncedText : item.sentText;
    const operationId = typeof item === 'string' ? null : item.operationId;
    const itemVersion = typeof item === 'object' && item !== null && typeof item.baseVersion === 'number'
      ? item.baseVersion
      : null;
    if (sync.textVersion === 0 && typeof item === 'object' && item !== null && typeof item.baseText === 'string' && !sync.lastSyncedText) {
      sync.lastSyncedText = item.baseText;
    }
    if (patchText.length > WS_PATCH_MAX_CHARS) {
      q.shift();
      state.setPatchQueue(q, padId);
      if (q.length === 0) hideOfflineBanner();
      sync.pendingTarget = sentText;
      if (itemVersion !== null && sync.textVersion === 0) sync.textVersion = itemVersion;
      void httpFallback(padId, sync);
      return;
    }
    if (sendPatchOverWs(patchText, sentText, padId, sync, operationId, sync.textVersion === 0 ? itemVersion : null)) {
      q.shift();
      state.setPatchQueue(q, padId);
      if (q.length === 0) hideOfflineBanner();
    }
    return; // wait for ACK to send the next item
  }

  // 2) Send new local edits (shadow → current textarea).
  const currentText = sync.pendingTarget ?? (padId === state.currentPadId ? textarea().value : sync.lastSyncedText);
  sync.pendingTarget = currentText;
  if (currentText === sync.lastSyncedText) return;
  const dmp = getDmp();
  if (!dmp) return;
  const patches = dmp.patch_make(sync.lastSyncedText, currentText);
  const patchText = dmp.patch_toText(patches);
  if (!patchText) { sync.lastSyncedText = currentText; return; }
  if (patchText.length > WS_PATCH_MAX_CHARS) {
    void httpFallback(padId, sync);
    return;
  }
  sendPatchOverWs(patchText, currentText, padId, sync);
}

// Store the pad's unsent edits in localStorage while there is no usable
// connection. Does NOT advance the confirmed shadow (that only happens on ACK).
function enqueuePatch(padId, sync, target, operationId = null, announce = true) {
  if (target === sync.lastSyncedText) return;
  const dmp = getDmp();
  if (!dmp) return;
  let patchText = '';
  try {
    patchText = dmp.patch_toText(dmp.patch_make(sync.lastSyncedText, target));
  } catch {
    return;
  }
  if (!patchText) return;
  const q = state.getPatchQueue(padId);
  q.length = 0;
  q.push({
    patchText,
    sentText: target,
    baseText: sync.lastSyncedText,
    baseVersion: sync.textVersion,
    operationId: operationId || `${clientInstanceId}:${padId}:${++patchSeq}`,
  });
  state.setPatchQueue(q, padId);
  if (announce) showOfflineBanner();
}

function queueOfflineDiff(padId, sync) {
  const target = padId === state.currentPadId ? textarea().value : (sync.pendingTarget ?? sync.lastSyncedText);
  enqueuePatch(padId, sync, target);
}

// HTTP fallback used when the WS is CLOSED or patch exceeds WS frame limit.
async function httpFallback(padId, sync) {
  if (composing) return; // see pump() — never write mid-composition
  if (sync.inflight) return; // one in-flight at a time
  const currentText = padId === state.currentPadId ? textarea().value : sync.lastSyncedText;
  const targetText = sync.pendingTarget ?? currentText;
  sync.pendingTarget = targetText;
  if (targetText === sync.lastSyncedText) return;
  if (typeof window.diff_match_patch !== 'function') return;

  const requestToken = ++sync.requestToken; // monotonic per-pad, never reset
  const baseVersion = sync.textVersion;
  sync.inflight = { kind: 'http', sentText: targetText, requestToken };
  let shouldPump = false;
  try {
    const data = await updatePadText(padId, targetText, state.wsId, baseVersion);
    if (sync.inflight?.kind !== 'http' || sync.inflight.requestToken !== requestToken) return;
    if (data && data.conflict) {
      await mergeAndResync(targetText, data.text, data.textVersion, padId, sync, requestToken);
    } else {
      sync.textVersion = Math.max(sync.textVersion, data?.textVersion || 0);
      sync.lastSyncedText = targetText;
    }
    shouldPump = true;
  } catch (e) {
    if (e && e.status === 409 && e.data) {
      if (sync.inflight?.kind === 'http' && sync.inflight.requestToken === requestToken) {
        await mergeAndResync(targetText, e.data.text, e.data.textVersion, padId, sync, requestToken);
      }
      shouldPump = true;
    } else if (e && [400, 401, 403, 404, 413].includes(e.status)) {
      console.warn('Non-retryable text sync error:', e);
      showToast(e.message || '保存失败，请检查权限或内容长度', 'error');
    } else {
      console.warn('Failed to sync text:', e);
      enqueuePatch(padId, sync, targetText);
    }
  } finally {
    if (sync.inflight?.kind === 'http' && sync.inflight.requestToken === requestToken) {
      sync.inflight = null;
    }
    if (shouldPump) pump(padId);
  }
}

// --- Text state ---

// Apply a full authoritative body for a pad. Guarded so a stale (lower-version)
// full-text GET can never overwrite a newer WS-delivered body (P2 #5).
export function applyTextState(text, version, padId = state.currentPadId) {
  const sync = getPadSync(padId);
  text = text || '';
  const nextVersion = version || 0;
  if (nextVersion < sync.textVersion) return;
  const ta = textarea();
  setEditorText(ta, text);
  sync.textVersion = Math.max(sync.textVersion, nextVersion);
  sync.lastSyncedText = text;
  saveOfflinePadBody(padId, text, sync.textVersion);
  updateTextStats();
}

// Load a full snapshot without discarding a local operation that is queued or
// awaiting ACK. This is used after reconnects and patch-apply failures, where
// the snapshot can race the local write. The next ACK still replaces the shadow
// with the server's authoritative body.
export function applyLoadedText(text, version, padId = state.currentPadId) {
  const sync = getPadSync(padId);
  const q = state.getPatchQueue(padId);
  const hasPending = sync.pendingTarget !== null || !!sync.inflight || q.length > 0;
  const queuedTarget = q.length > 0 && typeof q[q.length - 1] !== 'string' ? q[q.length - 1].sentText : null;
  const target = sync.pendingTarget
    ?? sync.inflight?.sentText
    ?? queuedTarget
    ?? textarea().value;
  if (!hasPending) {
    applyTextState(text, version, padId);
    return;
  }
  sync.textVersion = Math.max(sync.textVersion, version || 0);
  if (!sync.lastSyncedText && typeof text === 'string') {
    sync.lastSyncedText = text;
  }
  if (padId === state.currentPadId) {
    setEditorText(textarea(), target);
    updateTextStats();
  }
}

// --- Remote text merge ---

function queueRemoteText(text, version, sync, force = false) {
  if (!force && version <= sync.textVersion) return;
  const last = sync.pendingRemoteOps[sync.pendingRemoteOps.length - 1];
  if (last && last.kind === 'text') {
    sync.pendingRemoteOps[sync.pendingRemoteOps.length - 1] = { kind: 'text', text, version, force };
  } else {
    sync.pendingRemoteOps.push({ kind: 'text', text, version, force });
  }
}

function applyRemoteTextNow(remoteText, version, force, padId, sync) {
  if (!force && version <= sync.textVersion) return;
  const hadLocal = sync.pendingTarget !== null
    || !!sync.inflight
    || (padId === state.currentPadId && textarea().value !== sync.lastSyncedText);
  const merged = mergePendingTarget(remoteText, sync);
  if (padId === state.currentPadId) applyTextState(merged, version, padId);
  else sync.textVersion = Math.max(sync.textVersion, version);
  sync.lastSyncedText = remoteText;
  if (hadLocal) sync.pendingTarget = merged;
}

function applyPendingRemoteText(padId = state.currentPadId) {
  const sync = getPadSync(padId);
  while (sync.pendingRemoteOps.length > 0) {
    const op = sync.pendingRemoteOps.shift();
    if (op.kind === 'patch') {
      applyRemotePatchNow(op.patchText, op.version, padId, op.operationId);
    } else {
      applyRemoteTextNow(op.text, op.version, op.force, padId, sync);
    }
  }
  hideRemoteHint();
}

function showRemoteHint() {
  const hint = $('#remote-hint');
  if (hint) hint.hidden = false;
}

function hideRemoteHint() {
  const hint = $('#remote-hint');
  if (hint) hint.hidden = true;
}

export function applyRemoteText(text, version, padId = state.currentPadId, force = false) {
  const sync = getPadSync(padId);
  if (version <= sync.textVersion) return;
  if (!force && document.activeElement === textarea()) {
    queueRemoteText(text, version, sync);
    showRemoteHint();
    return;
  }
  if (composing && document.activeElement === textarea()) {
    queueRemoteText(text, version, sync, true);
    showRemoteHint();
    return;
  }
  applyRemoteTextNow(text, version, force, padId, sync);
}

/**
 * Apply a remote patch to the editor while preserving cursor position.
 *
 * Patch frames carry the diff only — the body is rebuilt by applying the
 * patch to the confirmed shadow; when that fails the editor resyncs over
 * HTTP. Falls back to full-text replacement if patch_apply reports failures.
 */
export function applyRemotePatch(
  patchText,
  version,
  padId = state.currentPadId,
  operationId = null
) {
  const sync = getPadSync(padId);
  if (operationId && sync.seenOperations.has(operationId)) return;
  if (!operationId && version <= sync.textVersion) return;
  if (typeof window.diff_match_patch !== 'function') return;
  const ta = textarea();
  if (composing && document.activeElement === ta) {
    sync.pendingRemoteOps.push({ kind: 'patch', patchText, version, operationId });
    return;
  }
  applyRemotePatchNow(patchText, version, padId, operationId);
}

function applyRemotePatchNow(patchText, version, padId, operationId) {
  const sync = getPadSync(padId);
  const dmp = getDmp();
  let patches;
  try {
    patches = dmp.patch_fromText(patchText);
  } catch {
    return;
  }
  const ta = textarea();
  // Apply patch against the shadow (last confirmed server state), not the dirty
  // textarea value which may contain unsent local edits.
  const [newText, results] = dmp.patch_apply(patches, sync.lastSyncedText);
  if (!Array.isArray(results) || results.some((r) => !r)) {
    console.warn('applyRemotePatch: patch failed to apply cleanly — resyncing from server');
    sync.pendingRemoteOps.length = 0;
    loadPadContent();
    return;
  }
  // Preserve unsent local edits (e.g. text typed during the 300ms debounce
  // window): rebase them onto the new remote text instead of discarding them.
  const hadLocal = sync.pendingTarget !== null || !!sync.inflight || ta.value !== sync.lastSyncedText;
  const mergedText = mergePendingTarget(newText, sync);
  if (padId === state.currentPadId) setEditorText(ta, mergedText);
  sync.textVersion = Math.max(sync.textVersion, version);
  // Shadow becomes the post-remote confirmed state; any surviving local delta
  // will be re-sent on the next send (currentText !== shadow).
  sync.lastSyncedText = newText;
  saveOfflinePadBody(padId, newText, sync.textVersion);
  if (hadLocal) sync.pendingTarget = mergedText;
  if (operationId) rememberOperation(sync, operationId);
  if (padId === state.currentPadId) updateTextStats();
}

export function applyPatchNack(text, version, padId = state.currentPadId, reason = null) {
  const sync = getPadSync(padId);
  if (version < sync.textVersion) return;
  const authoritative = text || '';
  if (reason === 'text_too_long') {
    sync.lastSyncedText = authoritative;
    sync.textVersion = version;
    sync.inflight = null;
    sync.pendingTarget = null;
    state.setPatchQueue([], padId);
    showToast('内容已超过字数上限，未能保存完整更改', 'error');
    return;
  }

  const ta = textarea();
  const prevShadow = sync.lastSyncedText;
  const localText = sync.pendingTarget
    ?? sync.inflight?.sentText
    ?? (padId === state.currentPadId ? ta.value : prevShadow);

  let nextLocal = localText;
  const dmp = getDmp();
  if (dmp && localText !== prevShadow) {
    try {
      const localPatches = dmp.patch_make(prevShadow, localText);
      const [merged, results] = dmp.patch_apply(localPatches, authoritative);
      if (Array.isArray(results) && results.every(Boolean)) {
        nextLocal = merged;
      }
    } catch {}
  }

  sync.lastSyncedText = authoritative;
  sync.textVersion = version;
  sync.inflight = null;
  sync.pendingTarget = nextLocal;
  state.setPatchQueue([], padId);
  if (padId === state.currentPadId && nextLocal !== ta.value) {
    setEditorText(ta, nextLocal);
  }
  clearTimeout(sync.nackRetryTimer);
  sync.nackRetryTimer = null;
  const ws = state.ws;
  if (padId === state.currentPadId && ws && ws.readyState === WebSocket.OPEN && ws.padId === padId) {
    if (sync.consecutiveNacks < 3 && nextLocal !== authoritative) {
      sync.consecutiveNacks += 1;
      const jitterMs = 30 + Math.floor(Math.random() * 90);
      sync.nackRetryTimer = setTimeout(() => {
        sync.nackRetryTimer = null;
        pump(padId);
      }, jitterMs);
    } else {
      sync.consecutiveNacks = 0;
      void httpFallback(padId, sync);
    }
  } else {
    enqueuePatch(padId, sync, nextLocal, null, false);
  }
}

// --- Offline banner ---

export function showOfflineBanner() {
  const banner = $('#offline-banner');
  if (banner) banner.hidden = false;
}

export function hideOfflineBanner() {
  const banner = $('#offline-banner');
  if (banner) banner.hidden = true;
}

// --- Send path (patch over WS, HTTP fallback) ---

function sendText() {
  // Read-only mode (gated deployment, no write grant): never build a patch.
  // The textarea is also readOnly, so this is belt-and-braces against
  // programmatic value changes.
  if (isReadOnly() || !findPad(state.currentPadId)) return;
  const sync = getPadSync(state.currentPadId);
  sync.pendingTarget = textarea().value;
  clearTimeout(state.sendTimeout);
  state.sendTimeout = setTimeout(sendTextNow, 300);
}

export async function sendTextNow(padId = state.currentPadId) {
  state.sendTimeout = null;
  if (padId == null || isReadOnly() || !findPad(padId)) return;
  const sync = getPadSync(padId);
  const currentText = padId === state.currentPadId ? textarea().value : sync.lastSyncedText;
  // Record the latest intended text; the pipeline re-diffs shadow → target
  // once the in-flight op is acknowledged.
  const targetText = sync.pendingTarget ?? currentText;
  sync.pendingTarget = targetText;
  if (targetText === sync.lastSyncedText && state.getPatchQueue(padId).length === 0) return;
  if (typeof window.diff_match_patch !== 'function') return;

  const ws = state.ws;
  if (ws && ws.readyState === WebSocket.OPEN && ws.padId === padId) {
    pump(padId);
  } else if (!ws || ws.readyState === WebSocket.CONNECTING || ws.padId !== padId) {
    // Queue for when connection opens — pad-scoped. (P1 #2: shadow is NOT
    // advanced here, so a failed locked-pad unlock preserves the queue.)
    queueOfflineDiff(padId, sync);
  } else {
    // WS closed — HTTP fallback.
    await httpFallback(padId, sync);
  }
}

// Server rejected our HTTP write because its text diverged from our base. Merge
// our local edits (relative to the last confirmed shadow) onto the server's
// current text and re-save; if the merge can't be clean, keep the server text
// locally to avoid silent divergence.
async function mergeAndResync(localText, serverText, serverVersion, padId, sync, requestToken) {
  let merged = serverText;
  const dmp = getDmp();
  if (dmp && localText !== sync.lastSyncedText) {
    const localPatches = dmp.patch_make(sync.lastSyncedText, localText);
    const [m, results] = dmp.patch_apply(localPatches, serverText);
    if (results.every(Boolean)) merged = m;
  }
  try {
    if (sync.inflight?.kind !== 'http' || sync.inflight.requestToken !== requestToken) return;
    const data = await updatePadText(padId, merged, state.wsId, serverVersion);
    if (sync.inflight?.kind !== 'http' || sync.inflight.requestToken !== requestToken) return;
    sync.textVersion = Math.max(sync.textVersion, data?.textVersion || serverVersion || 0);
    sync.lastSyncedText = merged;
    sync.inflight = null;
    if (padId === state.currentPadId) {
      setEditorText(textarea(), merged);
    }
  } catch (e) {
    // Couldn't persist the merge — at least adopt the server's text locally.
    console.warn('Failed to resync after conflict:', e);
    if (sync.inflight?.kind === 'http' && sync.inflight.requestToken === requestToken) {
      sync.inflight = null;
    }
    sync.textVersion = Math.max(sync.textVersion, serverVersion || 0);
    sync.lastSyncedText = serverText;
    if (e && [400, 401, 403, 404, 413].includes(e.status)) {
      showToast(e.message || '保存冲突后同步失败', 'error');
    }
  }
}

// Flush the offline queue for a pad over the open WS. Safe to call on connect:
// items stay in localStorage until a WS is actually open (P1 #2).
export function flushPatchQueue(padId = state.currentPadId) {
  const ws = state.ws;
  if (padId == null || !ws || ws.readyState !== WebSocket.OPEN || ws.padId !== padId) return;
  pump(padId);
}

const MAX_EMBEDDED_IMAGE_LENGTH = 75_000;
const MAX_PAD_TEXT_LENGTH = 100_000;
const deferredImagePastes = [];
let imagePasteGeneration = 0;

export function cancelPendingImagePastes() {
  imagePasteGeneration++;
  deferredImagePastes.length = 0;
}

function findClipboardImage(clipboardData) {
  if (!clipboardData) return null;
  return Array.from(clipboardData.files).find((file) => file.type.startsWith('image/'))
    ?? Array.from(clipboardData.items)
      .find((item) => item.kind === 'file' && item.type.startsWith('image/'))?.getAsFile();
}

function embedClipboardImage(file) {
  if (!isInlineImageType(file.type)) throw new Error('This image type cannot be embedded offline');
  // Check the encoded size before reading the blob into memory.
  const encodedLength = `data:${file.type};base64,`.length + 4 * Math.ceil(file.size / 3);
  if (encodedLength > MAX_EMBEDDED_IMAGE_LENGTH) throw new Error('Image too large to embed (max ~56KB)');
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.addEventListener('load', () => resolve(reader.result));
    reader.addEventListener('error', () => reject(new Error('Failed to read clipboard image')));
    reader.readAsDataURL(file);
  });
}

async function handleImagePaste(e) {
  const file = findClipboardImage(e.clipboardData);
  if (!file) return;
  e.preventDefault();
  if (isReadOnly()) return;

  const padId = state.currentPadId;
  const pad = findPad(padId);
  if (!pad || (pad.hasPassword && !getPadToken(padId))) return;
  if (file.size === 0 || file.size > MAX_FILE_SIZE) {
    showToast('图片为空或超过 100 MB', 'error');
    return;
  }
  const generation = imagePasteGeneration;
  const padToken = getPadToken(padId);
  const ta = e.currentTarget;
  const originalText = ta.value;
  const originalStart = ta.selectionStart;
  const originalEnd = ta.selectionEnd;
  const canInsert = () => padId === state.currentPadId && generation === imagePasteGeneration
    && padToken === getPadToken(padId) && !isReadOnly();

  let url;
  let filename = file.name || 'image';
  try {
    if (navigator.onLine) {
      try {
        const uploaded = await uploadPadAttachment(file, padId);
        filename = uploaded.originalName || filename;
        url = `/api/files/${uploaded.id}`;
      } catch (error) {
        if (!error.isNetworkError) throw error;
      }
    }
    if (!canInsert()) return;
    if (!url) url = await embedClipboardImage(file);
  } catch (error) {
    if (canInsert()) showToast(error.message, 'error');
    return;
  }

  const insertImage = () => {
    if (!canInsert()) return;
    const text = ta.value;
    const start = mapCaret(originalText, text, originalStart);
    const mappedEnd = mapCaret(originalText, text, originalEnd);
    // Replace the selected text only if it survived edits during the upload.
    const end = text.slice(start, mappedEnd) === originalText.slice(originalStart, originalEnd)
      ? mappedEnd : start;
    const alt = filename.replace(/[\r\n]/g, ' ').replace(/[\\[\]`*_<>!&]/g, '\\$&');
    const leadingBreak = start > 0 && text[start - 1] !== '\n' ? '\n' : '';
    const image = `${leadingBreak}![${alt}](${url})\n`;
    const nextText = text.slice(0, start) + image + text.slice(end);
    if (nextText.length > MAX_PAD_TEXT_LENGTH) {
      showToast('Image does not fit within the 100,000-character pad limit', 'error');
      return;
    }

    const moveCaret = ta.selectionStart === start && ta.selectionEnd === mappedEnd;
    setEditorText(ta, nextText);
    if (moveCaret) ta.setSelectionRange(start + image.length, start + image.length);
    sendText();
    updateTextStats();
  };
  if (!canInsert()) return;
  if (composing) deferredImagePastes.push(insertImage);
  else insertImage();
}

/**
 * On unload, if WS is closed and there's unsynced text, flush into the
 * queue so it's sent on next page load once WS reopens.
 */
function handleBeforeUnload() {
  const ws = state.ws;
  if (ws && ws.readyState === WebSocket.OPEN) return;
  const padId = state.currentPadId;
  if (padId == null || isReadOnly() || !findPad(padId)) return;
  const sync = getPadSync(padId);
  const ta = textarea();
  if (!ta || ta.value === sync.lastSyncedText) return;
  try {
    enqueuePatch(padId, sync, ta.value, null, false);
  } catch {}
}

export function initTextSync() {
  const ta = textarea();
  const applyHint = $('#remote-hint-apply');
  if (applyHint) {
    applyHint.addEventListener('click', () => applyPendingRemoteText());
  }
  ta.addEventListener('input', (e) => {
    updateCurrentPadTitle(ta.value, state.currentPadId);
    if (!e.isComposing && !composing) sendText();
    scheduleTextStats();
  });
  // Selection changes refresh the "选中 N 字" counter; debounced so dragging
  // a selection doesn't re-scan the whole document per pixel.
  document.addEventListener('selectionchange', scheduleTextStats);
  ta.addEventListener('blur', () => {
    // Safety net: if `compositionend` never fires (IME cancelled, editor
    // hidden), stop suspending sends before applying the deferred body.
    endComposition();
    applyPendingRemoteText();
  });
  ta.addEventListener('paste', handleImagePaste);
  ta.addEventListener('compositionstart', () => {
    clearTimeout(compositionTimer);
    compositionTimer = null;
    composing = true;
  });
  ta.addEventListener('compositionend', () => {
    clearTimeout(compositionTimer);
    compositionTimer = setTimeout(endComposition, 0);
  });
  window.addEventListener('beforeunload', handleBeforeUnload);
  window.addEventListener('pagehide', handleBeforeUnload);
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState !== 'visible') return;
    const padId = state.currentPadId;
    if (padId == null || !findPad(padId)) return;
    if (!state.ws || state.ws.readyState !== WebSocket.OPEN) return;
    const sync = getPadSync(padId);
    const hasPending = sync.pendingTarget !== null
      || !!sync.inflight
      || state.getPatchQueue(padId).length > 0;
    if (!hasPending) void loadPadContent();
  });
  // Restore lastSyncedText from any queued patches on load
  setTimeout(flushPatchQueue, 2000); // try flush after WS has had a chance to connect
  updateTextStats();
}
