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
    if docker exec "$container" sh -c 'curl -sf --max-time 2 "http://127.0.0.1:${PORT:-8000}/api/health/ready" >/dev/null' >/dev/null 2>&1; then
      return
    fi
    sleep 1
  done
  printf 'error: readiness check timed out\n' >&2
  return 1
}

fixture() {
  docker exec -i -e DRILL_STATE="${2:-}" "$container" bash -s -- "$1" <<'BASH'
set -euo pipefail

stage="${1:-}"
state_file="/tmp/drill-state.env"
base="http://127.0.0.1:${PORT:-8000}"

json_str() {
  local json="$1" key="$2"
  printf '%s' "$json" | grep -oE "\"${key}\":\"[^\"]*\"" | head -n1 | sed -E 's/^"[^"]+":"(.*)"$/\1/'
}

json_num() {
  local json="$1" key="$2"
  printf '%s' "$json" | grep -oE "\"${key}\":[0-9]+" | head -n1 | cut -d: -f2
}

api_req() {
  local method="$1" path="$2" expect="$3" body="${4:-}"
  local hdr="/tmp/drill-hdr.$$" out="/tmp/drill-out.$$"
  local args=(-sS --max-time 5 -D "$hdr" -o "$out" -w '%{http_code}' -X "$method" -H "Origin: ${PUBLIC_ORIGIN}")
  if [[ -n "${cookie:-}" ]]; then
    args+=(-H "Cookie: ${cookie}")
  fi
  if [[ -n "$body" ]]; then
    args+=(-H 'Content-Type: application/json' --data "$body")
  fi
  local code
  code="$(curl "${args[@]}" "${base}${path}")"
  if [[ "$code" != "$expect" ]]; then
    printf 'error: %s %s expected HTTP %s, got %s: %s\n' "$method" "$path" "$expect" "$code" "$(cat "$out")" >&2
    rm -f "$hdr" "$out"
    exit 1
  fi
  cat "$out"
  rm -f "$hdr" "$out"
}

upload_file() {
  local pad_id="$1" src="$2" name="$3"
  local out="/tmp/drill-up.$$"
  local code
  code="$(curl -sS --max-time 5 -o "$out" -w '%{http_code}' \
    -X POST \
    -H "Origin: ${PUBLIC_ORIGIN}" \
    -H "Cookie: ${cookie}" \
    -F "padId=${pad_id}" \
    -F "file=@${src};filename=${name}" \
    "${base}/api/upload")"
  if [[ "$code" != "200" ]]; then
    printf 'error: POST /api/upload expected HTTP 200, got %s: %s\n' "$code" "$(cat "$out")" >&2
    rm -f "$out"
    exit 1
  fi
  cat "$out"
  rm -f "$out"
}

write_text() {
  local pad_id="$1" text="$2" base_version="$3"
  local resp
  resp="$(api_req PUT "/api/pads/${pad_id}/text" 200 "{\"text\":\"${text}\",\"baseVersion\":${base_version}}")"
  json_num "$resp" textVersion
}

if [[ "$stage" == "seed" ]]; then
  hdr="/tmp/drill-reg-hdr.$$"
  out="/tmp/drill-reg-out.$$"
  code="$(curl -sS --max-time 5 -D "$hdr" -o "$out" -w '%{http_code}' \
    -X POST -H "Origin: ${PUBLIC_ORIGIN}" -H 'Content-Type: application/json' --data '{}' \
    "${base}/api/auth/register")"
  [[ "$code" == "200" ]] || { printf 'error: register failed (%s): %s\n' "$code" "$(cat "$out")" >&2; exit 1; }
  cookie="$(grep -i '^set-cookie:' "$hdr" | head -n1 | sed -E 's/^[^:]+:[[:space:]]*([^;]+).*/\1/' | tr -d '\r')"
  rm -f "$hdr" "$out"
  [[ -n "$cookie" ]] || { printf 'error: missing Set-Cookie\n' >&2; exit 1; }

  api_req POST /api/write-access/redeem 200 "{\"passphrase\":\"${WRITE_PASSPHRASES}\"}" >/dev/null
  pad_json="$(api_req POST /api/pads 200)"
  pad_id="$(json_num "$pad_json" id)"
  pad_ver="$(json_num "$pad_json" textVersion)"
  title="Backup drill title"
  api_req PATCH "/api/pads/${pad_id}" 200 "{\"title\":\"${title}\"}" >/dev/null
  text="Before backup $(cat /proc/sys/kernel/random/uuid)"
  text_version="$(write_text "$pad_id" "$text" "$pad_ver")"

  dd if=/dev/urandom of=/tmp/before.bin bs=1024 count=1 status=none
  up_json="$(upload_file "$pad_id" /tmp/before.bin before.bin)"
  original_file_id="$(json_str "$up_json" id)"
  original_b64="$(base64 -w0 /tmp/before.bin 2>/dev/null || base64 /tmp/before.bin | tr -d '\n')"
  rm -f /tmp/before.bin

  printf 'cookie=%q\n' "$cookie"
  printf 'pad_id=%q\n' "$pad_id"
  printf 'title=%q\n' "$title"
  printf 'text=%q\n' "$text"
  printf 'text_version=%q\n' "$text_version"
  printf 'original_file_id=%q\n' "$original_file_id"
  printf 'original_b64=%q\n' "$original_b64"
elif [[ "$stage" == "mutate" ]]; then
  printf '%s\n' "$DRILL_STATE" > "$state_file"
  # shellcheck disable=SC1090
  source "$state_file"
  rm -f "$state_file"
  api_req PATCH "/api/pads/${pad_id}" 200 '{"title":"Mutated title after backup"}' >/dev/null
  write_text "$pad_id" "After backup $(cat /proc/sys/kernel/random/uuid)" "$text_version" >/dev/null
  dd if=/dev/urandom of=/tmp/after.bin bs=128 count=1 status=none
  later_json="$(upload_file "$pad_id" /tmp/after.bin after.bin)"
  rm -f /tmp/after.bin
  later_file_id="$(json_str "$later_json" id)"
  later_filename="$(json_str "$later_json" filename)"
  api_req DELETE /api/write-access/release 200 >/dev/null

  printf '%s\n' "$DRILL_STATE"
  printf 'later_file_id=%q\n' "$later_file_id"
  printf 'later_filename=%q\n' "$later_filename"
else
  [[ "$stage" == "verify" ]] || { printf 'error: unknown stage %s\n' "$stage" >&2; exit 1; }
  printf '%s\n' "$DRILL_STATE" > "$state_file"
  # shellcheck disable=SC1090
  source "$state_file"
  rm -f "$state_file"
  pad_json="$(api_req GET "/api/pads/${pad_id}" 200)"
  got_text="$(json_str "$pad_json" text)"
  got_ver="$(json_num "$pad_json" textVersion)"
  [[ "$got_text" == "$text" ]] || { printf 'error: restored pad text mismatch\n' >&2; exit 1; }
  [[ "$got_ver" == "$text_version" ]] || { printf 'error: restored pad version mismatch\n' >&2; exit 1; }

  state_json="$(api_req GET /api/state 200)"
  printf '%s' "$state_json" | grep -qF "\"title\":\"${title}\"" || { printf 'error: restored pad title mismatch\n' >&2; exit 1; }

  printf '%s' "$original_b64" | base64 -d > /tmp/expected-before.bin
  api_req GET "/api/files/${original_file_id}" 200 > /tmp/got-before.bin
  cmp -s /tmp/expected-before.bin /tmp/got-before.bin || { printf 'error: restored upload bytes mismatch\n' >&2; exit 1; }

  api_req GET "/api/files/${later_file_id}" 404 >/dev/null
  [[ ! -e "/app/data/files/${later_filename}" ]] || { printf 'error: post-backup upload survived on disk\n' >&2; exit 1; }

  new_text="Write after restore $(cat /proc/sys/kernel/random/uuid)"
  new_ver="$(write_text "$pad_id" "$new_text" "$got_ver")"
  [[ "$new_ver" == "$((got_ver + 1))" ]] || { printf 'error: unexpected post-restore version\n' >&2; exit 1; }
  check_json="$(api_req GET "/api/pads/${pad_id}" 200)"
  [[ "$(json_str "$check_json" text)" == "$new_text" ]] || { printf 'error: post-restore text mismatch\n' >&2; exit 1; }

  dd if=/dev/urandom of=/tmp/restored.bin bs=128 count=1 status=none
  upload_file "$pad_id" /tmp/restored.bin restored.bin >/dev/null
  rm -f /tmp/expected-before.bin /tmp/got-before.bin /tmp/restored.bin
fi
BASH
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
