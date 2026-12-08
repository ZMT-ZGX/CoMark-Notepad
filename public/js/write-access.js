// Write-access gate UI.
//
// In "gated" deployments every visitor is read-only until they hold a grant
// (a redeemed passphrase, or admin-granted trusted status). This module
// polls /api/write-access/status, toggles the editor's readOnly flag, shows
// the banner + passphrase modal, and exposes the admin member-management
// panel (X-Admin-Token is kept strictly in memory and never persisted to
// Web Storage so break-glass credentials never survive reload or leak via storage).
import { state, $, showToast } from './core.js';
import { openModal, closeModal, withPending } from './modal-manager.js';
import { setEditorToolbarReadOnly } from './editor-ux.js';
import {
  fetchWriteStatus,
  redeemPassphraseApi,
  releaseWriteAccessApi,
  updateProfileApi,
  fetchMe,
  fetchMembersApi,
  grantMemberWriteApi,
  revokeMemberWriteApi,
} from './server.js';

// --- State: values only — every mutation goes through a core.js setter ---
state.setAdminToken(null);

const textarea = () => $('#text-input');

/** Write buttons that must be disabled while read-only. */
function writeButtons() {
  return [
    document.querySelector('.upload-btn'),
    $('#generate-invite-btn'),
    $('#pad-lock-btn'),
    $('#file-input'),
  ].filter(Boolean);
}

export function isReadOnly() {
  return state.gated && !state.writeAccess.allowed;
}

function applyReadOnlyMode() {
  const ro = isReadOnly();
  const ta = textarea();
  if (ta) ta.readOnly = ro;
  const banner = $('#write-access-banner');
  if (banner) banner.hidden = !ro;
  for (const btn of writeButtons()) {
    if (btn.tagName === 'INPUT') btn.disabled = ro;
    else btn.toggleAttribute('disabled', ro);
  }
  setEditorToolbarReadOnly(ro);
  // Writable-state chip (gated mode + grant held): shows remaining days and
  // the release button. Without the chip the release action is reachable
  // from no UI at all — the API exists but no element bound to it.
  const chip = $('#write-access-chip');
  if (chip) chip.hidden = !(state.gated && state.writeAccess.allowed);
  // Reflect remaining time so a writer sees expiry coming.
  const meta = $('#write-access-meta');
  if (meta) {
    const wa = state.writeAccess;
    if (state.gated && wa.allowed && !wa.permanent && wa.daysRemaining != null) {
      meta.textContent = `写权限剩余 ${wa.daysRemaining} 天`;
      meta.hidden = false;
    } else {
      meta.hidden = true;
    }
  }
}

async function refreshWriteStatus() {
  try {
    const data = await fetchWriteStatus();
    state.setWriteAccess({ gated: !!data.gated, writeAccess: data.writeAccess });
    applyReadOnlyMode();
  } catch {
    // If the status call fails, assume open so a transient error never locks
    // a legitimate writer out of their own editor.
  }
}

// --- Passphrase modal ---

function showPassphraseModal() {
  const m = $('#write-access-modal');
  if (!m) return;
  openModal(m);
  const input = $('#write-access-passphrase');
  const err = $('#write-access-error');
  if (err) err.hidden = true;
  if (input) {
    input.value = '';
    setTimeout(() => input.focus(), 0);
  }
}

function hidePassphraseModal() {
  closeModal('write-access-modal');
}

async function submitPassphrase() {
  const input = $('#write-access-passphrase');
  const err = $('#write-access-error');
  if (!input) return;
  const phrase = input.value;
  if (!phrase) return;
  try {
    const data = await redeemPassphraseApi(phrase);
    state.setWriteAccess({ gated: state.gated, writeAccess: data.writeAccess });
    applyReadOnlyMode();
    hidePassphraseModal();
    showToast('已解锁编辑权限');
    if (!state.ws || state.ws.readyState !== WebSocket.OPEN) {
      import('./ws.js').then((m) => m.connectWS?.());
    } else {
      // Re-send any edits queued while read-only.
      import('./text-sync.js').then((m) => m.flushPatchQueue?.());
    }
  } catch (e) {
    if (err) {
      err.textContent = e.code === 'INVALID_PASSPHRASE' ? '口令错误' : e.message;
      err.hidden = false;
    }
  }
}

// --- Release ---

async function releaseAccess() {
  const { showConfirmModal } = await import('./modals.js');
  showConfirmModal(
    '放弃写权限？',
    '确定放弃当前写权限？此 Pad 将变为只读。',
    '放弃',
    async () => {
      try {
        await releaseWriteAccessApi();
        await refreshWriteStatus();
        showToast('已切换为只读');
      } catch (e) {
        showToast((e && e.message) || '释放写权限失败', 'error');
      }
    }
  );
}

// --- Profile (display name) modal ---

let profileFetchSeq = 0;
let membersRenderSeq = 0;

function showProfileModal() {
  const m = $('#profile-modal');
  if (!m) return;
  openModal(m);
  const input = $('#profile-name');
  const err = $('#profile-error');
  if (err) err.hidden = true;
  const seq = ++profileFetchSeq;
  fetchMe()
    .then((me) => {
      if (seq !== profileFetchSeq || m.hidden) return;
      if (input) input.value = (me && me.displayName) || '';
    })
    .catch(() => {});
  setTimeout(() => input && input.focus(), 0);
}

function hideProfileModal() {
  closeModal('profile-modal');
}

async function submitProfile() {
  const input = $('#profile-name');
  const err = $('#profile-error');
  if (!input) return;
  const name = input.value.trim();
  try {
    await updateProfileApi(name || null);
    hideProfileModal();
    showToast('已保存昵称', 'success');
    const { refreshPresenceName } = await import('./presence.js');
    refreshPresenceName();
  } catch (e) {
    if (err) {
      err.textContent = e.message;
      err.hidden = false;
    }
  }
}

// --- Admin member panel ---

function showMembersModal() {
  const m = $('#members-modal');
  if (!m) return;
  openModal(m);
  const tokenInput = $('#members-admin-token');
  if (tokenInput) tokenInput.value = state.adminToken || '';
  renderMembersList();
  setTimeout(() => tokenInput && tokenInput.focus(), 0);
}

function hideMembersModal() {
  closeModal('members-modal');
}

function createEmptyMemberRow(text) {
  const li = document.createElement('li');
  li.className = 'members-empty';
  li.textContent = text;
  return li;
}

function createMemberActionBtn(code, action, label) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'member-action';
  btn.dataset.code = code;
  btn.dataset.action = action;
  btn.textContent = label;
  return btn;
}

async function renderMembersList() {
  const token = state.adminToken;
  const list = $('#members-list');
  if (!list) return;
  const seq = ++membersRenderSeq;
  if (!token) {
    list.replaceChildren(createEmptyMemberRow('请先输入管理员令牌'));
    return;
  }
  list.replaceChildren(createEmptyMemberRow('加载中…'));
  try {
    const members = await fetchMembersApi(token);
    if (seq !== membersRenderSeq) return;
    if (!members.length) {
      list.replaceChildren(createEmptyMemberRow('暂无成员'));
      return;
    }
    const rows = members.map((m) => {
      const li = document.createElement('li');
      li.className = 'member-row';
      li.dataset.code = m.code;

      const nameEl = document.createElement('span');
      nameEl.className = 'member-name';
      nameEl.textContent = m.displayName || m.code.slice(0, 8);

      const trusted = !!(m.writeAccess && m.writeAccess.allowed && m.writeAccess.permanent);
      const temp = !!(m.writeAccess && m.writeAccess.allowed && !m.writeAccess.permanent);
      const days = m.writeAccess && m.writeAccess.daysRemaining;

      const tag = document.createElement('span');
      if (trusted) {
        tag.className = 'member-tag trusted';
        tag.textContent = '永久';
      } else if (temp) {
        tag.className = 'member-tag temp';
        tag.textContent = `临时 ${days ?? 0}天`;
      } else {
        tag.className = 'member-tag none';
        tag.textContent = '只读';
      }

      li.append(nameEl, tag);
      if (!trusted) li.appendChild(createMemberActionBtn(m.code, 'trust', '授予永久'));
      if (trusted || temp) li.appendChild(createMemberActionBtn(m.code, 'revoke', '撤销'));
      return li;
    });
    list.replaceChildren(...rows);
  } catch (e) {
    if (seq !== membersRenderSeq) return;
    list.replaceChildren(createEmptyMemberRow(String(e.message || e)));
  }
}

async function saveAdminToken() {
  const input = $('#members-admin-token');
  if (!input) return;
  const token = input.value.trim();
  state.setAdminToken(token || null);
  await renderMembersList();
}

async function onMemberAction(e) {
  const btn = e.target.closest('.member-action');
  if (!btn) return;
  const row = btn.closest('.member-row');
  if (!row) return;
  const code = row.dataset.code;
  const action = btn.dataset.action;
  const token = state.adminToken;
  if (!token) {
    showToast('请先输入管理员令牌');
    return;
  }
  try {
    await withPending(btn, async () => {
      if (action === 'trust') {
        await grantMemberWriteApi(code, token);
        showToast('已授予永久写权限', 'success');
      } else {
        await revokeMemberWriteApi(code, token);
        showToast('已撤销写权限');
      }
      await renderMembersList();
    });
  } catch (err) {
    showToast(err.message, 'error');
  }
}

// Called from ws.js when the server signals write access was lost mid-session.
export function handleWriteDenied() {
  refreshWriteStatus().then(() => {
    applyReadOnlyMode();
    showPassphraseModal();
  });
}

// --- Boot ---

export function initWriteAccess() {
  const openBtn = $('#write-access-open-btn');
  if (openBtn) openBtn.addEventListener('click', showPassphraseModal);

  const submitBtn = $('#write-access-submit');
  if (submitBtn) submitBtn.addEventListener('click', (e) => withPending(e.currentTarget, submitPassphrase));
  const phraseInput = $('#write-access-passphrase');
  if (phraseInput) {
    phraseInput.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        $('#write-access-submit')?.click();
      }
    });
  }
  const cancelBtn = $('#write-access-cancel');
  if (cancelBtn) cancelBtn.addEventListener('click', hidePassphraseModal);

  const releaseBtn = $('#write-access-release');
  if (releaseBtn) releaseBtn.addEventListener('click', releaseAccess);

  const profileBtn = $('#profile-btn');
  if (profileBtn) profileBtn.addEventListener('click', showProfileModal);
  const profileName = $('#profile-name');
  if (profileName) {
    profileName.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        $('#profile-submit')?.click();
      }
    });
  }
  const profileSubmit = $('#profile-submit');
  if (profileSubmit) profileSubmit.addEventListener('click', (e) => withPending(e.currentTarget, submitProfile));
  const profileCancel = $('#profile-cancel');
  if (profileCancel) profileCancel.addEventListener('click', hideProfileModal);

  const membersBtn = $('#members-btn');
  if (membersBtn) membersBtn.addEventListener('click', showMembersModal);
  const membersClose = $('#members-close');
  if (membersClose) membersClose.addEventListener('click', hideMembersModal);
  const membersTokenInput = $('#members-admin-token');
  if (membersTokenInput) {
    membersTokenInput.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') {
        e.preventDefault();
        $('#members-save-token')?.click();
      }
    });
  }
  const membersSaveToken = $('#members-save-token');
  if (membersSaveToken) membersSaveToken.addEventListener('click', (e) => withPending(e.currentTarget, saveAdminToken));
  const membersList = $('#members-list');
  if (membersList) membersList.addEventListener('click', onMemberAction);

  refreshWriteStatus();
  // Lightweight poll: re-check after reconnects and every 5 minutes so an
  // expired grant flips the editor to read-only without a manual reload.
  setInterval(refreshWriteStatus, 5 * 60 * 1000);
}
