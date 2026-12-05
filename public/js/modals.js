import { state, $, showToast, getPadToken, setPadToken } from './core.js';
import { setPadPassword, unlockPadApi } from './server.js';
import { refreshPads, loadPadContent, updateLockButton, renderPadTabs } from './pads.js';
import { connectWS } from './ws.js';
import { openModal, closeModal, withPending } from './modal-manager.js';

// --- Password Modal ---

let passwordMode = 'set';

export function showPasswordModal(mode) {
  passwordMode = mode;
  const modal = $('#password-modal');
  const title = $('#password-modal-title');
  const desc = $('#password-modal-desc');
  const input = $('#password-input');
  const confirmInput = $('#password-confirm');
  const currentInput = $('#password-current');
  const confirmBtn = $('#password-confirm-btn');
  const error = $('#password-error');

  error.hidden = true;
  input.value = '';
  confirmInput.value = '';
  currentInput.value = '';

  if (mode === 'set') {
    title.textContent = '设置口令';
    desc.textContent = '设一个口令，别人打开这份手记时需要它。';
    currentInput.hidden = true;
    confirmInput.hidden = false;
    confirmBtn.textContent = '设置口令';
    confirmBtn.className = 'modal-btn confirm';
  } else if (mode === 'change') {
    title.textContent = '修改口令';
    desc.textContent = '输入新口令。留空则取消口令。';
    currentInput.hidden = false;
    currentInput.placeholder = '当前口令（如果解锁已过期）';
    confirmInput.hidden = false;
    confirmBtn.textContent = '更新';
    confirmBtn.className = 'modal-btn confirm';
  }

  openModal(modal);
  input.focus();
}

function hidePasswordModal() {
  closeModal('password-modal');
}

export function initPasswordModal() {
  $('#password-cancel').addEventListener('click', hidePasswordModal);

  $('#password-confirm-btn').addEventListener('click', (e) => withPending(e.currentTarget, async () => {
    const password = $('#password-input').value;
    const confirm = $('#password-confirm').value;
    const currentPassword = $('#password-current').value;
    const error = $('#password-error');

    if (password && password !== confirm) {
      error.textContent = '两次口令不一致';
      error.hidden = false;
      return;
    }

    try {
      const data = await setPadPassword(state.currentPadId, password || null, currentPassword);
      if (data.token) setPadToken(state.currentPadId, data.token);
      else setPadToken(state.currentPadId, null);

      hidePasswordModal();
      await refreshPads();
      showToast(password ? '已设置口令' : '已取消口令');
    } catch (e) {
      error.textContent = e.message;
      error.hidden = false;
    }
  }));
}

// --- Unlock Modal ---

let unlockTargetPadId = null;

export function showUnlockModal(padId) {
  if (!$('#unlock-modal').hidden) return;
  unlockTargetPadId = padId;
  $('#unlock-error').hidden = true;
  $('#unlock-input').value = '';
  openModal('unlock-modal');
  $('#unlock-input').focus();
}

function hideUnlockModal() {
  closeModal('unlock-modal');
  unlockTargetPadId = null;
}

export function initUnlockModal() {
  $('#unlock-cancel').addEventListener('click', hideUnlockModal);

  $('#unlock-confirm-btn').addEventListener('click', (e) => withPending(e.currentTarget, async () => {
    const padId = unlockTargetPadId;
    if (!padId) return;
    const password = $('#unlock-input').value;
    const error = $('#unlock-error');
    error.hidden = true;

    try {
      const data = await unlockPadApi(padId, password);
      if (data.token) setPadToken(padId, data.token);
      hideUnlockModal();
      if (state.currentPadId !== padId) return;
      // Re-fetch state with the new unlock token so gated file metadata for
      // this pad becomes visible without a full page reload.
      await refreshPads();
      await loadPadContent();
      connectWS();
      renderPadTabs();
      updateLockButton();
      showToast('已解锁');
    } catch (e) {
      error.textContent = e.message;
      error.hidden = false;
    }
  }));

  $('#unlock-input').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') $('#unlock-confirm-btn').click();
  });
}

// --- Confirm Modal ---

export function showConfirmModal(title, desc, okText, onConfirm) {
  $('#confirm-title').textContent = title;
  $('#confirm-desc').textContent = desc;
  $('#confirm-ok').textContent = okText;
  openModal('confirm-modal');

  const okBtn = $('#confirm-ok');
  const cancelBtn = $('#confirm-cancel');

  function cleanup() {
    closeModal('confirm-modal');
  }

  cancelBtn.onclick = cleanup;
  okBtn.onclick = () => withPending(okBtn, async () => {
    cleanup();
    await onConfirm();
  });
}
