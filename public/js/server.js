import { state, padAuthHeaders, safeJsonParse } from './core.js';

async function requestJson(url, options = {}, fallbackError = 'Request failed', enrichError = null) {
  const res = await fetch(url, options);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    const err = new Error(data.error || fallbackError);
    if (enrichError) enrichError(err, res, data);
    throw err;
  }
  return data;
}

function withAdminHeader(headers = {}) {
  return state.adminToken ? { ...headers, 'X-Admin-Token': state.adminToken } : headers;
}

// --- Pad API ---

export async function fetchState() {
  // All stored unlock tokens so locked pads' file lists are included when unlocked.
  return requestJson('/api/state', { headers: padAuthHeaders() }, 'Failed to load state');
}

export async function fetchPadContent(padId) {
  return fetch(`/api/pads/${encodeURIComponent(padId)}`, { headers: padAuthHeaders(padId) });
}

export async function updatePadText(padId, text, wsId, baseVersion) {
  return requestJson(
    `/api/pads/${encodeURIComponent(padId)}/text`,
    {
      method: 'PUT',
      headers: padAuthHeaders(padId, { 'Content-Type': 'application/json' }),
      // Always sent: the server rejects a full-text write without baseVersion.
      body: JSON.stringify({ text, _wsId: wsId, baseVersion: baseVersion ?? 0 }),
    },
    'Failed to sync text',
    (err, res, data) => {
      err.message = data.error || 'Failed to sync text';
      err.status = res.status;
      err.data = data;
    }
  );
}

export async function createPadApi() {
  return requestJson('/api/pads', { method: 'POST' }, 'Failed to create pad');
}

export async function renamePadApi(padId, title) {
  return updatePadMetaApi(padId, { title }, '重命名失败');
}

export async function updatePadMetaApi(padId, patch, errMsg = '更新属性失败') {
  const headers = withAdminHeader(padAuthHeaders(padId, { 'Content-Type': 'application/json' }));
  return requestJson(
    `/api/pads/${encodeURIComponent(padId)}`,
    { method: 'PATCH', headers, body: JSON.stringify(patch) },
    errMsg
  );
}

export async function searchPadsApi(query, signal) {
  return requestJson(
    `/api/search?q=${encodeURIComponent(query)}`,
    { headers: padAuthHeaders(), signal },
    '搜索失败'
  );
}

export async function deletePadApi(padId) {
  await requestJson(
    `/api/pads/${encodeURIComponent(padId)}`,
    { method: 'DELETE', headers: withAdminHeader(padAuthHeaders(padId)) },
    'Delete failed'
  );
}

export async function setPadPassword(padId, password, currentPassword, wsId = state.wsId) {
  const body = { password: password || null };
  if (currentPassword) body.currentPassword = currentPassword;
  if (wsId) body._wsId = wsId;
  return requestJson(
    `/api/pads/${encodeURIComponent(padId)}/password`,
    {
      method: 'POST',
      headers: withAdminHeader(padAuthHeaders(padId, { 'Content-Type': 'application/json' })),
      body: JSON.stringify(body),
    },
    'Failed to set password'
  );
}

export async function unlockPadApi(padId, password) {
  return requestJson(
    `/api/pads/${encodeURIComponent(padId)}/unlock`,
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ password }),
    },
    'Wrong password'
  );
}

// --- Revision history & trash API ---

export async function listRevisionsApi(padId) {
  return requestJson(
    `/api/pads/${encodeURIComponent(padId)}/revisions`,
    { headers: withAdminHeader(padAuthHeaders(padId)) },
    'Failed to load revisions'
  );
}

export async function getRevisionApi(padId, revisionId) {
  return requestJson(
    `/api/pads/${encodeURIComponent(padId)}/revisions/${encodeURIComponent(revisionId)}`,
    { headers: withAdminHeader(padAuthHeaders(padId)) },
    'Failed to load revision'
  );
}

export async function restoreRevisionApi(padId, revisionId, baseVersion, wsId = state.wsId) {
  const body = { baseVersion };
  if (wsId) body._wsId = wsId;
  return requestJson(
    `/api/pads/${encodeURIComponent(padId)}/revisions/${encodeURIComponent(revisionId)}/restore`,
    {
      method: 'POST',
      headers: withAdminHeader(padAuthHeaders(padId, { 'Content-Type': 'application/json' })),
      body: JSON.stringify(body),
    },
    'Restore failed',
    (err, _res, data) => {
      err.conflict = !!data.conflict;
      err.text = data.text;
      err.textVersion = data.textVersion;
    }
  );
}

export async function listTrashApi() {
  return requestJson('/api/trash', { headers: withAdminHeader() }, 'Failed to load trash');
}

export async function restoreTrashApi(padId) {
  return requestJson(
    `/api/trash/${encodeURIComponent(padId)}/restore`,
    { method: 'POST', headers: withAdminHeader() },
    'Restore failed'
  );
}

export async function purgeTrashApi(padId) {
  return requestJson(
    `/api/trash/${encodeURIComponent(padId)}`,
    { method: 'DELETE', headers: withAdminHeader() },
    'Purge failed'
  );
}

// --- Write-access gate API ---

export async function fetchWriteStatus() {
  const res = await fetch('/api/write-access/status');
  if (!res.ok) throw new Error(`HTTP ${res.status}`);
  return res.json();
}

export async function redeemPassphraseApi(passphrase) {
  return requestJson(
    '/api/write-access/redeem',
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ passphrase }),
    },
    'Failed',
    (err, res, data) => {
      err.code = data.code;
      err.status = res.status;
    }
  );
}

export async function releaseWriteAccessApi() {
  const res = await fetch('/api/write-access/release', { method: 'DELETE' });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || '释放写权限失败');
  return true;
}

export async function updateProfileApi(displayName) {
  return requestJson(
    '/api/auth/me',
    {
      method: 'PATCH',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ displayName: displayName ?? null }),
    },
    'Failed to update profile'
  );
}

// --- Admin member management (X-Admin-Token header) ---

export async function fetchMembersApi(adminToken) {
  const data = await requestJson(
    '/api/members',
    { headers: { 'X-Admin-Token': adminToken } },
    'Admin access denied'
  );
  return data.members;
}

export async function grantMemberWriteApi(code, adminToken) {
  const data = await requestJson(
    `/api/members/${encodeURIComponent(code)}/write`,
    { method: 'POST', headers: { 'X-Admin-Token': adminToken } },
    'Grant failed'
  );
  return data.grant;
}

export async function revokeMemberWriteApi(code, adminToken) {
  await requestJson(
    `/api/members/${encodeURIComponent(code)}/write`,
    { method: 'DELETE', headers: { 'X-Admin-Token': adminToken } },
    'Revoke failed'
  );
  return true;
}

// --- File API ---

export async function deleteFileApi(fileId, padId) {
  await requestJson(
    `/api/files/${encodeURIComponent(fileId)}`,
    {
      method: 'DELETE',
      headers: withAdminHeader(padAuthHeaders(padId || state.currentPadId, { 'Content-Type': 'application/json' })),
      body: JSON.stringify({ _wsId: state.wsId }),
    },
    'Delete failed'
  );
}

export async function convertFileApi(fileId, padId) {
  return requestJson(
    `/api/convert/${encodeURIComponent(fileId)}`,
    {
      method: 'POST',
      headers: padAuthHeaders(padId || state.currentPadId, { 'Content-Type': 'application/json' }),
      body: JSON.stringify({ _wsId: state.wsId }),
    },
    'Conversion failed'
  );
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
  return requestJson(
    '/api/invitations',
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ maxUses: 5 }),
    },
    'Failed to create invitation'
  );
}

export async function redeemInvitation(token) {
  return requestJson(
    '/api/invitations/redeem',
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ token }),
    },
    'Redeem failed'
  );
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
