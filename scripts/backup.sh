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

CONTAINER="${CONTAINER:-comark-notepad}"
BACKUP_DIR="${BACKUP_DIR:-./backups}"
RETENTION_DAYS="${RETENTION_DAYS:-14}"
STAMP="$(date +%Y%m%d-%H%M%S)"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if ! docker inspect "$CONTAINER" >/dev/null 2>&1; then
  echo "error: container '$CONTAINER' is not running" >&2
  exit 1
fi

mkdir -p "$BACKUP_DIR"

# Whatever happens below, this run leaves nothing staged in the data volume.
# The host copy is only made after verification succeeds, so a failed run has
# nothing there worth keeping — and without this, a verification failure that
# repeats nightly would park a full database snapshot in the volume on every
# attempt, filling the very disk the live database writes to.
cleanup() {
  docker exec "$CONTAINER" rm -f \
    "/app/data/backups/$STAMP.db" \
    "/app/data/backups/$STAMP.db-wal" \
    "/app/data/backups/$STAMP.db-shm" \
    "/app/data/backups/$STAMP-files.tgz" \
    /app/data/backups/sqlite-backup.js \
    || echo "warning: could not remove the staged backup files" >&2
}
trap cleanup EXIT

# The verifier is staged beside the snapshots it proves, inside the data
# volume. That location is load-bearing, for two reasons:
#   * Node resolves `require` from the SCRIPT's directory, not the working
#     directory. Started from /tmp it cannot see /app/node_modules and dies
#     with "Cannot find module 'better-sqlite3'" — which is what happened on
#     every run from v1.2.0 to v1.3.x, when it was copied to /tmp. Under
#     /app/data, resolution walks up to /app/node_modules.
#   * The volume is writable (the root filesystem is read-only) and owned by
#     the app user, so a file written here can be removed by it again. A file
#     `docker cp` leaves in /tmp is root-owned, and the app user cannot
#     delete it from there.
# Snapshots are staged in the same place, copied out, then deleted, so a
# half-written archive never lands in the host backup directory.
echo "[$STAMP] creating snapshot inside container..."
docker exec -i "$CONTAINER" \
  sh -c 'mkdir -p /app/data/backups && cat > /app/data/backups/sqlite-backup.js' \
  < "$SCRIPT_DIR/sqlite-backup.js"
docker exec -e STAMP="$STAMP" "$CONTAINER" node /app/data/backups/sqlite-backup.js

if docker exec "$CONTAINER" test -d /app/data/files; then
  docker exec -e STAMP="$STAMP" "$CONTAINER" \
    sh -c 'tar czf "/app/data/backups/${STAMP}-files.tgz" -C /app/data files'
  echo "  uploads archive ok"
else
  echo "  no uploads directory yet, skipping archive"
fi

echo "[$STAMP] copying to host: $BACKUP_DIR"
docker cp "$CONTAINER:/app/data/backups/$STAMP.db" "$BACKUP_DIR/$STAMP.db"
if docker exec "$CONTAINER" test -f "/app/data/backups/$STAMP-files.tgz"; then
  docker cp "$CONTAINER:/app/data/backups/$STAMP-files.tgz" "$BACKUP_DIR/$STAMP-files.tgz"
fi

# The staged snapshot, archive and verifier are removed by the EXIT trap.

echo "[$STAMP] pruning local backups older than ${RETENTION_DAYS} days"
find "$BACKUP_DIR" -name '*.db' -mtime "+${RETENTION_DAYS}" -delete
find "$BACKUP_DIR" -name '*-files.tgz' -mtime "+${RETENTION_DAYS}" -delete

echo "[$STAMP] backup complete:"
ls -lh "$BACKUP_DIR/$STAMP.db"
