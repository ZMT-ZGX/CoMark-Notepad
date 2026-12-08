#!/usr/bin/env bash
# Restore a backup produced by scripts/backup.sh.
# Usage: [CONTAINER=comark-notepad] [BACKUP_DIR=./backups] ./scripts/restore.sh <stamp>

set -euo pipefail

CONTAINER="${CONTAINER:-comark-notepad}"
BACKUP_DIR="${BACKUP_DIR:-./backups}"
STAMP="${1:-}"

fail() { printf 'error: %s\n' "$*" >&2; exit 1; }

[[ $# == 1 && "$STAMP" =~ ^[0-9]{8}-[0-9]{6}$ ]] || fail 'usage: ./scripts/restore.sh YYYYMMDD-HHMMSS'
BACKUP_DIR="$(cd -- "$BACKUP_DIR" && pwd -P)" || fail 'backup directory is unavailable'
[[ -f "$BACKUP_DIR/$STAMP.db" ]] || fail "$BACKUP_DIR/$STAMP.db not found"

# Use the existing container ID and exact image, even if the deployment tag changed.
container_info="$(docker inspect --type container --format '{{.Id}} {{.Image}} {{.State.Running}}' -- "$CONTAINER")"
read -r target image was_running <<< "$container_info"
mount_info="$(docker inspect --format '{{range .Mounts}}{{if eq .Destination "/app/data"}}{{.Type}}|{{.Name}}|{{.Source}}|{{.RW}}{{end}}{{end}}' "$target")"
IFS='|' read -r mount_type volume_name mount_path mount_rw <<< "$mount_info"
[[ "$mount_rw" == true ]] || fail 'the container needs a writable /app/data mount'
case "$mount_type" in
  volume) mount_source="$volume_name" ;;
  bind) mount_source="$mount_path" ;;
  *) fail "unsupported /app/data mount type: $mount_type" ;;
esac
[[ -n "$mount_source" ]] || fail 'the /app/data mount has no source'
if [[ "$BACKUP_DIR/" == "$mount_path/"* ]]; then
  fail 'the backup directory must be outside the data mount'
fi

# A fixed staging directory also prevents overlapping restores of the same mount.
staging=/app/data/.restore
helper=''
locked=false
phase=preflight

swap() {
  docker exec -i "$helper" sh -se -- "$staging" "$1" <<'SH'
stage=$1
previous="$stage/previous"
incoming="$stage/incoming"
data=/app/data

# Preserve the pre-restore DB while replacing it with a same-filesystem rename.
# Sidecars move out of SQLite's view before the new database can start.
if [ "$2" = apply ]; then
  mkdir "$stage/applying"
  trap 'rmdir "$stage/applying"' EXIT
  for name in store.db store.db-wal store.db-shm; do
    if [ -e "$data/$name" ] || [ -L "$data/$name" ]; then
      [ -f "$data/$name" ] && [ ! -L "$data/$name" ] || exit 1
    fi
  done
  if [ -e "$data/store.db" ]; then
    ln "$data/store.db" "$previous/store.db"
  fi
  for name in store.db-wal store.db-shm; do
    if [ -e "$data/$name" ]; then mv "$data/$name" "$previous/$name"; fi
  done
  if [ -d "$incoming/files" ]; then
    if [ -e "$data/files" ] || [ -L "$data/files" ]; then
      mv "$data/files" "$previous/files"
    fi
    mv "$incoming/files" "$data/files"
  fi
  mv -f "$incoming/store.db.tmp" "$data/store.db"
else
  [ ! -d "$stage/applying" ] || exit 1
  if [ ! -f "$incoming/store.db.tmp" ]; then
    # Move the new DB aside, including sidecars if it briefly started.
    mv "$data/store.db" "$incoming/store.db.tmp"
    rm -f "$data/store.db-wal" "$data/store.db-shm"
    if [ -f "$previous/store.db" ]; then mv "$previous/store.db" "$data/store.db"; fi
  fi
  for name in store.db-wal store.db-shm; do
    if [ -e "$previous/$name" ]; then mv "$previous/$name" "$data/$name"; fi
  done
  if [ -f "$stage/replace-files" ]; then
    if [ ! -d "$incoming/files" ]; then mv "$data/files" "$incoming/files"; fi
    if [ -e "$previous/files" ] || [ -L "$previous/files" ]; then
      mv "$previous/files" "$data/files"
    fi
  fi
fi
SH
}

cleanup() {
  local status=$? keep_staging=false
  trap - EXIT
  if [[ "$phase" == applying || "$phase" == starting ]]; then
    if docker stop "$target" >/dev/null && swap rollback; then
      printf 'Restore failed. Previous data restored.\n' >&2
    else
      printf 'error: rollback failed. Keep the service stopped and inspect %s/previous on the data mount.\n' "$staging" >&2
      keep_staging=true
      status=1
    fi
  fi
  if [[ "$phase" != preflight && "$phase" != done && "$keep_staging" == false && "$was_running" == true ]]; then
    if ! docker start "$target" >/dev/null; then
      printf 'error: could not restart the previous instance.\n' >&2
      status=1
    fi
  fi
  if [[ "$locked" == true && "$keep_staging" == false ]]; then
    docker exec "$helper" rm -rf "$staging" || printf 'warning: could not remove %s\n' "$staging" >&2
  fi
  if [[ -n "$helper" ]]; then
    docker rm -f "$helper" >/dev/null || printf 'warning: could not remove the restore helper\n' >&2
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

printf '[%s] validating and staging backup...\n' "$STAMP"
helper="$(docker run --detach --rm --network none --read-only --user 0:0 \
  --security-opt=no-new-privileges:true --cap-drop=ALL \
  --cap-add=CHOWN --cap-add=DAC_OVERRIDE --cap-add=FOWNER \
  --pids-limit=64 --memory=512m --entrypoint sleep \
  --mount "type=$mount_type,\"source=${mount_source//\"/\"\"}\",target=/app/data" \
  --mount "type=bind,\"source=${BACKUP_DIR//\"/\"\"}\",target=/backup,readonly" \
  "$image" 86400)"
docker exec "$helper" mkdir -m 700 "$staging" || fail "could not reserve $staging (check for an unfinished restore)"
locked=true

docker exec -i -w /app "$helper" sh -se -- "$staging" "$STAMP" <<'SH'
set -o pipefail
umask 077
stage=$1
incoming="$stage/incoming"
archive="/backup/$2-files.tgz"
if [ -e /app/data/store.db ]; then
  owner=$(stat -c '%u:%g' /app/data/store.db)
else
  owner=$(stat -c '%u:%g' /app/data)
fi
mkdir "$incoming" "$stage/previous"
cp "/backup/$2.db" "$incoming/store.db.tmp"

if [ -e "$archive" ] || [ -L "$archive" ]; then
  # Validate the exact archive we will extract, even if the host rotates backups.
  cp "$archive" "$stage/files.tgz"
  gzip -t "$stage/files.tgz"
  # Shipped backups contain one files directory and regular, flat upload names.
  # Reject links, special files, and entries outside that directory before extraction.
  tar -tvzf "$stage/files.tgz" | awk '
    NR == 1 && NF == 6 && $1 ~ /^d/ && $NF ~ /^files\/?$/ { next }
    NR == 1 || NF != 6 || $1 !~ /^-/ || $NF !~ /^files\/[[:alnum:]_.-]+$/ || $NF ~ /\/\.\.?$/ { bad = 1 }
    END { exit (bad || NR == 0) }
  ' || { printf 'error: unexpected entries in uploads archive\n' >&2; exit 1; }
  tar -xzof "$stage/files.tgz" -C "$incoming"
  rm "$stage/files.tgz"
  chown -R "$owner" "$incoming/files"
  chmod 700 "$incoming/files"
  find "$incoming/files" -type f -exec chmod 600 {} +
  touch "$stage/replace-files"
else
  printf 'No uploads archive. Checking that the snapshot has no attachments.\n'
  mkdir -m 700 "$incoming/files"
  chown "$owner" "$incoming/files"
  touch "$stage/replace-files"
fi

node - "$incoming" <<'JS'
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const Database = require('better-sqlite3');
const incoming = process.argv[2];
const db = new Database(path.join(incoming, 'store.db.tmp'), { fileMustExist: true });
try {
  assert.equal(db.pragma('integrity_check', { simple: true }), 'ok', 'SQLite integrity check');
  db.prepare('SELECT id, text, text_version FROM pads LIMIT 0').all();
  db.prepare('SELECT code FROM users LIMIT 0').all();
  for (const { filename, size } of db.prepare('SELECT filename, size FROM files').iterate()) {
    assert.match(filename, /^[a-zA-Z0-9_.-]+$/, 'invalid stored upload name');
    assert.ok(filename !== '.' && filename !== '..', 'invalid stored upload name');
    const file = fs.lstatSync(path.join(incoming, 'files', filename), { throwIfNoEntry: false });
    assert.ok(file?.isFile() && file.size === size, `missing or incomplete upload ${filename}`);
  }
} finally {
  db.close();
}
JS
rm -f "$incoming/store.db.tmp-wal" "$incoming/store.db.tmp-shm"
chmod 600 "$incoming/store.db.tmp"
chown "$owner" "$incoming/store.db.tmp"
SH

phase=stopping
printf '[%s] stopping container...\n' "$STAMP"
docker stop "$target" >/dev/null
phase=applying
printf '[%s] restoring database and uploads...\n' "$STAMP"
swap apply
phase=starting
printf '[%s] starting container...\n' "$STAMP"
docker start "$target" >/dev/null
printf '[%s] verifying instance readiness...\n' "$STAMP"
ready_ok=false
for _ in $(seq 1 30); do
  if docker exec "$target" wget -qO /dev/null 'http://127.0.0.1:8000/api/health/ready' 2>/dev/null; then
    ready_ok=true
    break
  fi
  sleep 1
done
[[ "$ready_ok" == true ]] || fail 'restored instance failed readiness check'
phase=done
printf '[%s] restore complete and verified ready.\n' "$STAMP"
