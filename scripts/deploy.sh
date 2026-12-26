#!/usr/bin/env bash
#
# Deploy Collab Notepad on this host, with automatic rollback on failure.
#
# Usage:
#   ./scripts/deploy.sh            # build from the current working tree and restart
#   ./scripts/deploy.sh --pull     # git pull first, then build and restart
#   ./scripts/deploy.sh --no-backup
#
# The script fails loudly and rolls back rather than leaving a broken instance
# up: before building it tags the currently running image, and if the new
# container does not become healthy it retags and restarts the old one.

set -euo pipefail

APP_SERVICE="${APP_SERVICE:-comark-notepad}"
IMAGE="${IMAGE:-comark-notepad:local}"
ROLLBACK_IMAGE="${ROLLBACK_IMAGE:-comark-notepad:rollback}"
HEALTH_TIMEOUT="${HEALTH_TIMEOUT:-120}"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR/.."

DO_PULL=0
DO_BACKUP=1
for arg in "$@"; do
  case "$arg" in
    --pull) DO_PULL=1 ;;
    --no-backup) DO_BACKUP=0 ;;
    -h | --help) sed -n '2,14p' "${BASH_SOURCE[0]}"; exit 0 ;;
    *) echo "unknown argument: $arg" >&2; exit 1 ;;
  esac
done

# --- Preflight ------------------------------------------------------------

if docker compose version >/dev/null 2>&1; then
  COMPOSE=(docker compose)
elif command -v docker-compose >/dev/null 2>&1; then
  COMPOSE=(docker-compose)
else
  echo "error: neither 'docker compose' nor 'docker-compose' is available" >&2
  exit 1
fi

if [ ! -f .env ]; then
  echo "error: .env is missing. Copy .env.example and fill in SESSION_SECRET and PUBLIC_ORIGIN." >&2
  exit 1
fi

if ! grep -Eq '^[[:space:]]*SESSION_SECRET=[^[:space:]#]+' .env; then
  echo "error: SESSION_SECRET is missing or empty in .env. Generate one with: openssl rand -hex 32" >&2
  exit 1
fi
if ! grep -Eq '^[[:space:]]*PUBLIC_ORIGIN=https?://[^[:space:]#]+' .env; then
  echo "error: PUBLIC_ORIGIN is missing or invalid in .env." >&2
  exit 1
fi

# --- Helpers --------------------------------------------------------------

container_status() {
  docker inspect --format \
    '{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}' \
    "$APP_SERVICE" 2>/dev/null || echo "missing"
}

wait_healthy() {
  local elapsed=0
  while [ "$elapsed" -lt "$HEALTH_TIMEOUT" ]; do
    local status
    status="$(container_status)"
    if [ "$status" = "healthy" ] && docker exec "$APP_SERVICE" sh -c 'curl -sf "http://127.0.0.1:${PORT:-8000}/api/health/ready" >/dev/null' >/dev/null 2>&1; then
      echo "container healthy & ready after ${elapsed}s"
      return 0
    fi
    sleep 3
    elapsed=$((elapsed + 3))
  done
  echo "error: container did not become ready within ${HEALTH_TIMEOUT}s (last status: $(container_status))" >&2
  return 1
}

rollback() {
  echo "!! deploy failed - rolling back" >&2
  if docker image inspect "$ROLLBACK_IMAGE" >/dev/null 2>&1; then
    docker tag "$ROLLBACK_IMAGE" "$IMAGE"
    "${COMPOSE[@]}" up -d --no-deps "$APP_SERVICE"
    if wait_healthy; then
      echo "rollback succeeded - previous version is running again"
    else
      echo "!! rollback did not become healthy - manual intervention required" >&2
      "${COMPOSE[@]}" logs --tail=100 "$APP_SERVICE" >&2 || true
    fi
  else
    echo "!! no rollback image was captured - cannot roll back automatically" >&2
    "${COMPOSE[@]}" logs --tail=100 "$APP_SERVICE" >&2 || true
  fi
  exit 1
}

# --- Deploy ---------------------------------------------------------------

if [ "$DO_PULL" -eq 1 ]; then
  echo "==> pulling latest code"
  git pull --ff-only
fi

if [ "$DO_BACKUP" -eq 1 ] && [ "$(docker inspect -f '{{.State.Running}}' "$APP_SERVICE" 2>/dev/null || echo false)" = "true" ]; then
  echo "==> backing up before deploy"
  CONTAINER="$APP_SERVICE" "$SCRIPT_DIR/backup.sh"
fi

# Capture the currently running container's exact image ID so rollback restores
# the actual running release rather than a stale/retagged `:local` pointer.
RUNNING_IMAGE_ID="$(docker inspect --type container --format '{{.Image}}' "$APP_SERVICE" 2>/dev/null || true)"
if [ -n "$RUNNING_IMAGE_ID" ]; then
  docker tag "$RUNNING_IMAGE_ID" "$ROLLBACK_IMAGE"
elif docker image inspect "$IMAGE" >/dev/null 2>&1; then
  docker tag "$IMAGE" "$ROLLBACK_IMAGE"
fi

echo "==> building"
"${COMPOSE[@]}" build "$APP_SERVICE"

echo "==> starting and waiting for readiness"
if ! "${COMPOSE[@]}" up -d || ! wait_healthy; then
  rollback
fi

echo "==> done"
"${COMPOSE[@]}" ps
