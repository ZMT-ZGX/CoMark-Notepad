import { state, padAuthHeaders, safeJsonParse, MAX_FILE_SIZE } from './core.js';

// --- Pad API ---

export async function fetchState() {
  // All stored unlock tokens so locked pads' file lists are included when unlocked.
  const res = await fetch('/api/state', { headers: padAuthHeaders() });
  if (!res.ok) throw new Error('Failed to load state');
  return res.json();
}

export async function fetchPadContent(padId) {
  return fetch(`/api/pads/${padId}`, { headers: padAuthHeaders(padId) });
}

export async function updatePadText(padId, text, wsId, baseVersion) {
  const headers = padAuthHeaders(padId, { 'Content-Type': 'application/json' });
  const body = { text, _wsId: wsId };
  // Always sent: the server rejects a full-text write that declares no base
  // version, so a conditional here would silently turn an unsynced pad into a
  // permanent 409. `text-sync` keeps textVersion numeric from pad load onward.
  body.baseVersion = baseVersion ?? 0;
  const res = await fetch(`/api/pads/${padId}/text`, {
    method: 'PUT',
    headers,
    body: JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const err = new Error('Failed to sync text');
    err.status = res.status;
    err.data = data;
    throw err;
  }
  return data;
}

export async function createPadApi() {
  const res = await fetch('/api/pads', { method: 'POST' });
  if (!res.ok) throw new Error('Failed to create pad');
  return res.json();
}

export async function renamePadApi(padId, title) {
  const headers = padAuthHeaders(padId, { 'Content-Type': 'application/json' });
  if (state.adminToken) headers['X-Admin-Token'] = state.adminToken;
  const res = await fetch(`/api/pads/${padId}`, {
    method: 'PATCH',
    headers,
    body: JSON.stringify({ title }),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || '重命名失败');
  return data;
}

export async function deletePadApi(padId) {
  const res = await fetch(`/api/pads/${padId}`, {
    method: 'DELETE',
    headers: padAuthHeaders(padId),
  });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Delete failed');
  }
}

export async function setPadPassword(padId, password, currentPassword, wsId = state.wsId) {
  const headers = padAuthHeaders(padId, { 'Content-Type': 'application/json' });
  const body = { password: password || null };
  if (currentPassword) body.currentPassword = currentPassword;
  if (wsId) body._wsId = wsId;
  const res = await fetch(`/api/pads/${padId}/password`, {
    method: 'POST',
    headers,
    body: JSON.stringify(body),
  });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Failed to set password');
  }
  return res.json();
}

export async function unlockPadApi(padId, password) {
  const res = await fetch(`/api/pads/${padId}/unlock`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ password }),
  });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Wrong password');
  }
  return res.json();
}

// --- Revision history & trash API ---

export async function listRevisionsApi(padId) {
  const res = await fetch(`/api/pads/${padId}/revisions`, { headers: padAuthHeaders(padId) });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Failed to load revisions');
  }
  return res.json();
}

export async function getRevisionApi(padId, revisionId) {
  const res = await fetch(`/api/pads/${padId}/revisions/${revisionId}`, {
    headers: padAuthHeaders(padId),
  });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Failed to load revision');
  }
  return res.json();
}

export async function restoreRevisionApi(padId, revisionId, baseVersion, wsId = state.wsId) {
  const headers = padAuthHeaders(padId, { 'Content-Type': 'application/json' });
  const body = { baseVersion };
  if (wsId) body._wsId = wsId;
  const res = await fetch(`/api/pads/${padId}/revisions/${revisionId}/restore`, {
    method: 'POST',
    headers,
    body: JSON.stringify(body),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const err = new Error(data.error || 'Restore failed');
    err.conflict = !!data.conflict;
    err.text = data.text;
    err.textVersion = data.textVersion;
    throw err;
  }
  return data;
}

export async function listTrashApi() {
  const res = await fetch('/api/trash');
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Failed to load trash');
  }
  return res.json();
}

export async function restoreTrashApi(padId) {
  const res = await fetch(`/api/trash/${padId}/restore`, { method: 'POST' });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Restore failed');
  }
  return res.json();
}

export async function purgeTrashApi(padId) {
  const res = await fetch(`/api/trash/${padId}`, { method: 'DELETE' });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Purge failed');
  }
  return res.json();
}

// --- Write-access gate API ---

export async function fetchWriteStatus() {
  const res = await fetch('/api/write-access/status');
  return res.json();
}

export async function redeemPassphraseApi(passphrase) {
  const res = await fetch('/api/write-access/redeem', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ passphrase }),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const err = new Error(data.error || 'Failed');
    err.code = data.code;
    err.status = res.status;
    throw err;
  }
  return data;
}

export async function releaseWriteAccessApi() {
  const res = await fetch('/api/write-access/release', { method: 'DELETE' });
  return res.ok;
}

export async function updateProfileApi(displayName) {
  const res = await fetch('/api/auth/me', {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ displayName: displayName ?? null }),
  });
  if (!res.ok) throw new Error('Failed to update profile');
  return res.json();
}

// --- Admin member management (X-Admin-Token header) ---

export async function fetchMembersApi(adminToken) {
  const res = await fetch('/api/members', { headers: { 'X-Admin-Token': adminToken } });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || 'Admin access denied');
  return data.members;
}

export async function grantMemberWriteApi(code, adminToken) {
  const res = await fetch(`/api/members/${code}/write`, {
    method: 'POST',
    headers: { 'X-Admin-Token': adminToken },
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || 'Grant failed');
  return data.grant;
}

export async function revokeMemberWriteApi(code, adminToken) {
  const res = await fetch(`/api/members/${code}/write`, {
    method: 'DELETE',
    headers: { 'X-Admin-Token': adminToken },
  });
  if (!res.ok) throw new Error('Revoke failed');
  return true;
}

// --- File API ---

export async function deleteFileApi(fileId, padId) {
  const headers = padAuthHeaders(padId || state.currentPadId, {
    'Content-Type': 'application/json',
  });
  const res = await fetch(`/api/files/${fileId}`, {
    method: 'DELETE',
    headers,
    body: JSON.stringify({ _wsId: state.wsId }),
  });
  if (!res.ok) {
    const data = await res.json().catch(() => ({}));
    throw new Error(data.error || 'Delete failed');
  }
}

export async function convertFileApi(fileId, padId) {
  const headers = padAuthHeaders(padId || state.currentPadId, {
    'Content-Type': 'application/json',
  });
  const res = await fetch(`/api/convert/${fileId}`, {
    method: 'POST',
    headers,
    body: JSON.stringify({ _wsId: state.wsId }),
  });
  const data = await res.json();
  if (!res.ok) throw new Error(data.error || 'Conversion failed');
  return data;
}

// --- Auth API ---

export async function fetchMe() {
  const res = await fetch('/api/auth/me');
  if (!res.ok) return null;
  return res.json();
}

export async function registerUser() {
  const res = await fetch('/api/auth/register', { method: 'POST' });
  if (!res.ok) return null;
  return res.json();
}

// --- Invitation API ---

export async function createInvitation() {
  const res = await fetch('/api/invitations', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ maxUses: 5 }),
  });
  if (!res.ok) throw new Error('Failed to create invitation');
  return res.json();
}

export async function redeemInvitation(token) {
  const res = await fetch('/api/invitations/redeem', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ token }),
  });
  if (!res.ok) {
    const data = await res.json();
    throw new Error(data.error || 'Redeem failed');
  }
  return res.json();
}

// --- Convert Capabilities ---

export async function loadConvertCapabilities() {
  try {
    const res = await fetch('/api/convert/capabilities');
    if (!res.ok) return null;
    return res.json();
  } catch {
    return null;
  }
}

// --- Upload with Progress ---

export function uploadWithProgress(formData, padToken, onProgress) {
  return new Promise((resolve, reject) => {
    const xhr = new XMLHttpRequest();
    xhr.open('POST', '/api/upload');
    xhr.timeout = 300000; // 5 minutes
    if (padToken) xhr.setRequestHeader('X-Pad-Token', padToken);

    xhr.upload.addEventListener('progress', (e) => {
      if (!e.lengthComputable) return;
      onProgress?.(Math.round((e.loaded / e.total) * 100));
    });

    xhr.addEventListener('load', () => {
      const data = safeJsonParse(xhr.responseText);
      if (xhr.status >= 200 && xhr.status < 300 && typeof data?.id === 'string') {
        resolve(data);
        return;
      }
      const error = new Error(data?.error || `Upload failed (HTTP ${xhr.status})`);
      error.status = xhr.status;
      reject(error);
    });

    function rejectNetworkError(message) {
      const error = new Error(message);
      error.isNetworkError = true;
      reject(error);
    }

    xhr.addEventListener('error', () => rejectNetworkError('Upload failed'));
    xhr.addEventListener('abort', () => reject(new Error('Upload canceled')));
    xhr.addEventListener('timeout', () => rejectNetworkError('Upload timed out'));
    xhr.send(formData);
  });
}
