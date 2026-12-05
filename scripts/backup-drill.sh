#!/usr/bin/env bash
# Build an isolated Compose deployment and exercise the shipped backup and restore scripts.
# Usage: ./scripts/backup-drill.sh

set -euo pipefail
umask 077
repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
docker compose version >/dev/null

work="$(mktemp -d "${TMPDIR:-/tmp}/notepad-drill.XXXXXXXX")"
# Docker Desktop can resolve its shared host paths consistently through a physical path.
work="$(cd -- "$work" && pwd -P)"
project="notepad-drill-$(basename -- "$work" | tr '[:upper:]' '[:lower:]' | cut -d. -f2)"
service=comark-notepad
container="$project-app"
image="$project:local"
backup_dir="$work/backups"
compose=(docker compose --project-name "$project" --env-file "$work/drill.env"
  -f "$repo/docker-compose.yml" -f "$work/compose.yml")

cleanup() {
  local status=$?
  trap - EXIT
  if [[ "$status" != 0 && -f "$work/compose.yml" ]]; then
    "${compose[@]}" logs --no-color --tail 100 "$service" >&2 || true
  fi
  if [[ -f "$work/compose.yml" ]]; then
    "${compose[@]}" down --volumes --rmi local || status=1
    if docker image inspect "$image" >/dev/null 2>&1; then
      docker image rm "$image" >/dev/null || status=1
    fi
  fi
  rm -rf -- "$work"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

cat > "$work/drill.env" <<EOF
SESSION_SECRET=$(openssl rand -hex 32)
PUBLIC_ORIGIN=https://backup-drill.invalid
WRITE_ACCESS_MODE=gated
WRITE_PASSPHRASES=$(openssl rand -hex 16)
EOF

# Override fixed deployment names and replace the service env file. Compose
# scopes the data volume and network to the unique project. Start only the app.
cat > "$work/compose.yml" <<EOF
services:
  $service:
    container_name: $container
    image: $image
    env_file: !override
      - $work/drill.env
EOF

"${compose[@]}" up --detach --build --no-deps "$service"

wait_ready() {
  local attempt
  for ((attempt = 1; attempt <= 60; attempt++)); do
    if docker exec "$container" node -e '
      fetch(`http://localhost:${process.env.PORT}/api/health/ready`, { signal: AbortSignal.timeout(1000) })
        .then((res) => { if (!res.ok) process.exitCode = 1; })
        .catch(() => { process.exitCode = 1; });
    ' >/dev/null 2>&1; then
      return
    fi
    sleep 1
  done
  printf 'error: readiness check timed out\n' >&2
  return 1
}

fixture() {
  docker exec -i "$container" node - "$@" <<'JS'
const assert = require('node:assert/strict');
const { randomBytes, randomUUID } = require('node:crypto');
const fs = require('node:fs');

async function main() {
  const [stage, stateJson = '{}'] = process.argv.slice(2);
  const state = JSON.parse(stateJson);
  const base = `http://localhost:${process.env.PORT}`;

  async function request(path, { method = 'GET', json, form, status = 200 } = {}) {
    const headers = { Origin: process.env.PUBLIC_ORIGIN };
    if (state.cookie) headers.Cookie = state.cookie;
    if (json !== undefined) headers['Content-Type'] = 'application/json';
    const res = await fetch(`${base}${path}`, {
      method,
      headers,
      body: json === undefined ? form : JSON.stringify(json),
      signal: AbortSignal.timeout(5000),
    });
    assert.equal(res.status, status, `${method} ${path}: ${res.status} ${res.statusText}`);
    return res;
  }

  async function write(text, baseVersion) {
    const res = await request(`/api/pads/${state.padId}/text`, {
      method: 'PUT',
      json: { text, baseVersion },
    });
    return (await res.json()).textVersion;
  }

  async function upload(bytes, filename) {
    const form = new FormData();
    form.append('padId', String(state.padId));
    form.append('file', new Blob([bytes], { type: 'application/octet-stream' }), filename);
    return (await request('/api/upload', { method: 'POST', form })).json();
  }

  if (stage === 'seed') {
    const register = await request('/api/auth/register', { method: 'POST', json: {} });
    state.cookie = register.headers.get('Set-Cookie').split(';')[0];
    await request('/api/write-access/redeem', {
      method: 'POST',
      json: { passphrase: process.env.WRITE_PASSPHRASES },
    });
    const pad = await (await request('/api/pads', { method: 'POST' })).json();
    state.padId = pad.id;
    state.title = 'Backup drill title';
    await request(`/api/pads/${state.padId}`, { method: 'PATCH', json: { title: state.title } });
    state.text = `Before backup ${randomUUID()}`;
    state.textVersion = await write(state.text, pad.textVersion);
    const bytes = randomBytes(1024);
    state.originalFileId = (await upload(bytes, 'before.bin')).id;
    state.originalBytes = bytes.toString('base64');
    console.log(JSON.stringify(state));
  } else if (stage === 'mutate') {
    await request(`/api/pads/${state.padId}`, {
      method: 'PATCH',
      json: { title: 'Mutated title after backup' },
    });
    await write(`After backup ${randomUUID()}`, state.textVersion);
    const file = await upload(randomBytes(128), 'after.bin');
    state.laterFileId = file.id;
    state.laterFilename = file.filename;
    // A successful write after restore must use the grant from the snapshot.
    await request('/api/write-access/release', { method: 'DELETE' });
    console.log(JSON.stringify(state));
  } else {
    assert.equal(stage, 'verify');
    const padPath = `/api/pads/${state.padId}`;
    const pad = await (await request(padPath)).json();
    assert.equal(pad.text, state.text, 'restored pad text');
    assert.equal(pad.textVersion, state.textVersion, 'restored text version');
    const st = await (await request('/api/state')).json();
    assert.equal(st.pads.find((p) => p.id === state.padId)?.title, state.title, 'restored pad title');
    const original = await request(`/api/files/${state.originalFileId}`);
    assert.deepEqual(Buffer.from(await original.arrayBuffer()), Buffer.from(state.originalBytes, 'base64'));
    await request(`/api/files/${state.laterFileId}`, { status: 404 });
    assert.ok(!fs.existsSync(`/app/data/files/${state.laterFilename}`), 'post-backup upload survived on disk');
    const text = `Write after restore ${randomUUID()}`;
    assert.equal(await write(text, pad.textVersion), pad.textVersion + 1);
    assert.equal((await (await request(padPath)).json()).text, text);
    await upload(randomBytes(128), 'restored.bin');
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
JS
}

wait_ready
printf 'Seeding pad, write grant and attachment...\n'
state="$(fixture seed)"
CONTAINER="$container" BACKUP_DIR="$backup_dir" "$repo/scripts/backup.sh"
snapshots=("$backup_dir/"*.db)
[[ ${#snapshots[@]} == 1 && -s "${snapshots[0]}" ]]
stamp="$(basename -- "${snapshots[0]}" .db)"
[[ -s "$backup_dir/$stamp-files.tgz" ]]
printf 'Writing changes after backup...\n'
state="$(fixture mutate "$state")"
CONTAINER="$container" BACKUP_DIR="$backup_dir" "$repo/scripts/restore.sh" "$stamp"
wait_ready
fixture verify "$state"
printf 'Backup drill passed. Restored text and bytes match, later changes are absent, and writes and uploads succeed.\n'
