#!/usr/bin/env bash
#
# Back up the running instance: a consistent SQLite snapshot + an archive of
# uploaded files.
#
# Why not just `cp store.db`? SQLite keeps a write-ahead log (store.db-wal)
# beside the database, so copying the main file while the server is running can
# capture a half-checkpointed database that will not open when you need it.
# scripts/sqlite-backup.js uses SQLite's backup API instead and runs inside the
# container so it can reuse the app's own better-sqlite3 build.
#
# Usage:
#   ./scripts/backup.sh
#   BACKUP_DIR=/mnt/nas/notepad RETENTION_DAYS=30 ./scripts/backup.sh
#
# Suggested cron (daily at 03:00):
#   0 3 * * * cd /srv/comark-notepad && ./scripts/backup.sh >> /var/log/notepad-backup.log 2>&1

set -euo pipefail
umask 077

CONTAINER="${CONTAINER:-comark-notepad}"
BACKUP_DIR="${BACKUP_DIR:-./backups}"
RETENTION_DAYS="${RETENTION_DAYS:-14}"
STAMP="$(date +%Y%m%d-%H%M%S)"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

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
# Whatever happens below, this run leaves nothing staged in the data volume.
# The host copy is only made after verification succeeds, so a failed run has
# nothing there worth keeping — and without this, a verification failure that
# repeats nightly would park a full database snapshot in the volume on every
# attempt, filling the very disk the live database writes to.
cleanup() {
  rm -f "$BACKUP_DIR/.$STAMP.db.tmp" "$BACKUP_DIR/.$STAMP-files.tgz.tmp" 2>/dev/null || true
  if [ "$LOCK_HELD" -eq 1 ]; then
    docker exec -e STAMP="$STAMP" "$CONTAINER" sh -c '
      rm -rf "/app/data/backups/${STAMP}-stage" /app/data/backups/.backup.lock
      rm -f "/app/data/backups/${STAMP}.db" \
            "/app/data/backups/${STAMP}.db-wal" \
            "/app/data/backups/${STAMP}.db-shm" \
            "/app/data/backups/${STAMP}-files.tgz" \
            /app/data/backups/sqlite-backup.js
    ' || echo "warning: could not remove the staged backup files" >&2
  fi
}
trap cleanup EXIT

# Serialize concurrent backups inside the container data volume.
docker exec "$CONTAINER" sh -c 'mkdir -p /app/data/backups && mkdir /app/data/backups/.backup.lock'
LOCK_HELD=1

# Hardlink active uploads (excluding in-flight *.part temp files) into a
# same-filesystem staging directory BEFORE snapshotting SQLite so files deleted
# concurrently keep their inodes intact until tar finishes.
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

# The verifier is staged beside the snapshots it proves, inside the data
# volume (pinned by tests/integrity.test.js).
echo "[$STAMP] creating snapshot inside container..."
docker exec -i "$CONTAINER" \
  sh -c 'mkdir -p /app/data/backups && cat > /app/data/backups/sqlite-backup.js' \
  < "$SCRIPT_DIR/sqlite-backup.js"
docker exec -e STAMP="$STAMP" -e FILES_DIR="/app/data/backups/${STAMP}-stage/files" "$CONTAINER" node /app/data/backups/sqlite-backup.js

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

# The staged snapshot, archive and verifier are removed by the EXIT trap.

echo "[$STAMP] pruning local backups older than ${RETENTION_DAYS} days"
find "$BACKUP_DIR" -maxdepth 1 -type f -name '[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]-[0-9][0-9][0-9][0-9][0-9][0-9].db' -mtime "+${RETENTION_DAYS}" -delete
find "$BACKUP_DIR" -maxdepth 1 -type f -name '[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]-[0-9][0-9][0-9][0-9][0-9][0-9]-files.tgz' -mtime "+${RETENTION_DAYS}" -delete

echo "[$STAMP] backup complete:"
ls -lh "$BACKUP_DIR/$STAMP.db"
