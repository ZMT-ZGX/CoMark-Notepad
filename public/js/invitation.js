import { $, showToast } from './core.js';
import { createInvitation, redeemInvitation } from './server.js';
import { refreshPads } from './pads.js';
import { openModal, closeModal, withPending } from './modal-manager.js';

async function generateInvitation() {
  try {
    const data = await createInvitation();
    showInviteTokenModal(data.token);
  } catch (e) {
    showToast(e.message);
  }
}

function showInviteTokenModal(token) {
  const modal = $('#invite-modal');
  if (!modal) return;
  const tokenBox = modal.querySelector('.invite-token-box');
  const tokenDisplay = modal.querySelector('.invite-token-display');
  if (tokenDisplay) tokenDisplay.textContent = token;
  if (tokenBox) tokenBox.hidden = false;
  openModal(modal);
}

function hideInviteModal() {
  closeModal('invite-modal');
}

function legacyCopy(text) {
  const ta = document.createElement('textarea');
  ta.value = text;
  ta.setAttribute('readonly', '');
  ta.style.position = 'fixed';
  ta.style.left = '-9999px';
  document.body.appendChild(ta);
  ta.select();
  let ok = false;
  try {
    ok = document.execCommand('copy');
  } catch {
    ok = false;
  }
  ta.remove();
  return ok;
}

function copyInviteToken() {
  const modal = $('#invite-modal');
  const token = modal?.querySelector('.invite-token-display')?.textContent;
  if (!token) return;
  if (navigator.clipboard?.writeText) {
    navigator.clipboard.writeText(token).then(
      () => showToast('Invite token copied!'),
      () => showToast(legacyCopy(token) ? 'Invite token copied!' : 'Copy failed')
    );
    return;
  }
  showToast(legacyCopy(token) ? 'Invite token copied!' : 'Copy not available in this browser context');
}

async function redeemInvite() {
  const input = $('#redeem-input');
  const error = $('#redeem-error');
  if (!input || !error) return;
  const token = input.value.trim();
  if (!token) { error.textContent = 'Please enter an invite token'; error.hidden = false; return; }

  try {
    const data = await redeemInvitation(token);
    hideInviteModal();
    showToast(`Access granted from ${data.grantorCode}`);
    await refreshPads();
  } catch (e) {
    error.textContent = e.message;
    error.hidden = false;
  }
}

export function toggleInviteModal() {
  const modal = $('#invite-modal');
  if (!modal) return;
  if (modal.hidden) {
    $('#redeem-error').hidden = true;
    const redeemInput = $('#redeem-input');
    if (redeemInput) redeemInput.value = '';
    const tokenBox = modal.querySelector('.invite-token-box');
    const tokenDisplay = modal.querySelector('.invite-token-display');
    if (tokenBox) tokenBox.hidden = true;
    if (tokenDisplay) tokenDisplay.textContent = '';
    openModal(modal);
  } else {
    hideInviteModal();
  }
}

export function initInvitation() {
  $('#invite-btn').addEventListener('click', toggleInviteModal);
  $('#generate-invite-btn').addEventListener('click', (e) => withPending(e.currentTarget, generateInvitation));
  $('#copy-invite-btn').addEventListener('click', copyInviteToken);
  $('#close-invite-btn').addEventListener('click', hideInviteModal);
  $('#redeem-invite-btn').addEventListener('click', (e) => withPending(e.currentTarget, redeemInvite));
  $('#redeem-input')?.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      $('#redeem-invite-btn')?.click();
    }
  });
}
