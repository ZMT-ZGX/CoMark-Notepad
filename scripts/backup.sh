#!/usr/bin/env bash
#
# Back up the running instance: a consistent SQLite snapshot + an archive of
# uploaded files.
#
# Uses the built-in `/app/comark-notepad backup` subcommand (SQLite online
# backup API + full integrity check + upload existence/size verification).
#
# Usage:
#   ./scripts/backup.sh
#   BACKUP_DIR=/mnt/nas/notepad RETENTION_DAYS=30 ./scripts/backup.sh

set -euo pipefail
umask 077

CONTAINER="${CONTAINER:-comark-notepad}"
BACKUP_DIR="${BACKUP_DIR:-./backups}"
RETENTION_DAYS="${RETENTION_DAYS:-14}"
STAMP="$(date +%Y%m%d-%H%M%S)"

if ! [[ "$RETENTION_DAYS" =~ ^[0-9]+$ ]]; then
  echo "error: RETENTION_DAYS must be a non-negative integer" >&2
  exit 1
fi

if [ "$(docker inspect -f '{{.State.Running}}' "$CONTAINER" 2>/dev/null || echo false)" != "true" ]; then
  echo "error: container '$CONTAINER' is not running" >&2
  exit 1
fi

mkdir -p "$BACKUP_DIR"

LOCK_HELD=0
cleanup() {
  rm -f "$BACKUP_DIR/.$STAMP.db.tmp" "$BACKUP_DIR/.$STAMP-files.tgz.tmp" 2>/dev/null || true
  if [ "$LOCK_HELD" -eq 1 ]; then
    docker exec -e STAMP="$STAMP" "$CONTAINER" sh -c '
      rm -rf "/app/data/backups/${STAMP}-stage" /app/data/backups/.backup.lock
      rm -f "/app/data/backups/${STAMP}.db" \
            "/app/data/backups/${STAMP}.db-wal" \
            "/app/data/backups/${STAMP}.db-shm" \
            "/app/data/backups/${STAMP}-files.tgz"
    ' || echo "warning: could not remove the staged backup files" >&2
  fi
}
trap cleanup EXIT

docker exec "$CONTAINER" sh -c 'mkdir -p /app/data/backups && mkdir /app/data/backups/.backup.lock'
LOCK_HELD=1

HAS_FILES="$(docker exec -e STAMP="$STAMP" "$CONTAINER" sh -c '
  stage="/app/data/backups/${STAMP}-stage/files"
  mkdir -p "$stage"
  count=0
  if [ -d /app/data/files ]; then
    for f in /app/data/files/*; do
      [ -f "$f" ] || continue
      case "$f" in *.part) continue ;; esac
      ln "$f" "$stage/$(basename "$f")" 2>/dev/null || cp -p "$f" "$stage/$(basename "$f")"
      count=$((count + 1))
    done
  fi
  echo "$count"
')"

echo "[$STAMP] creating snapshot inside container..."
docker exec -e STAMP="$STAMP" -e FILES_DIR="/app/data/backups/${STAMP}-stage/files" "$CONTAINER" /app/comark-notepad backup

if [ "$HAS_FILES" -gt 0 ] || docker exec "$CONTAINER" test -d /app/data/files; then
  docker exec -e STAMP="$STAMP" "$CONTAINER" \
    sh -c 'tar czf "/app/data/backups/${STAMP}-files.tgz" -C "/app/data/backups/${STAMP}-stage" files'
  echo "  uploads archive ok"
else
  echo "  no uploads directory yet, skipping archive"
fi

echo "[$STAMP] copying to host: $BACKUP_DIR"
docker cp "$CONTAINER:/app/data/backups/$STAMP.db" "$BACKUP_DIR/.$STAMP.db.tmp"
if docker exec "$CONTAINER" test -f "/app/data/backups/$STAMP-files.tgz"; then
  docker cp "$CONTAINER:/app/data/backups/$STAMP-files.tgz" "$BACKUP_DIR/.$STAMP-files.tgz.tmp"
  mv -f "$BACKUP_DIR/.$STAMP-files.tgz.tmp" "$BACKUP_DIR/$STAMP-files.tgz"
fi
mv -f "$BACKUP_DIR/.$STAMP.db.tmp" "$BACKUP_DIR/$STAMP.db"

echo "[$STAMP] pruning local backups older than ${RETENTION_DAYS} days"
find "$BACKUP_DIR" -maxdepth 1 -type f -name '[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]-[0-9][0-9][0-9][0-9][0-9][0-9].db' -mtime "+${RETENTION_DAYS}" -delete
find "$BACKUP_DIR" -maxdepth 1 -type f -name '[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]-[0-9][0-9][0-9][0-9][0-9][0-9]-files.tgz' -mtime "+${RETENTION_DAYS}" -delete

echo "[$STAMP] backup complete:"
ls -lh "$BACKUP_DIR/$STAMP.db"
