# AGENTS.md

> Convention file for AI agents and human contributors. Describes the v2.0.0 Rust repository layout, conventions, and invariants you must follow.

## Repository Layout

```text
CoMark-Notepad/
├── Cargo.toml / Cargo.lock       # Rust crate (v2.0.0, Edition 2021)
├── src/
│   ├── main.rs                   # Sync CLI dispatch (`backup`, `verify-restore`, `convert-worker`), Tokio boot, TTY QR, graceful shutdown
│   ├── lib.rs                    # Library crate root
│   ├── config.rs                 # Env var parsing & production config warnings
│   ├── state.rs                  # Shared AppState assembly (DB, services, WS hub, rate limiters)
│   ├── types.rs                  # Core domain types & WsServerMessage enum
│   ├── error.rs                  # AppError -> HTTP status / sanitized JSON mapping
│   ├── backup.rs                 # `backup` online snapshot verifier + `verify-restore` staged dir validator
│   ├── auth/                     # session.rs (HMAC-SHA256 tokens + revoked token cache)
│   ├── middleware/               # security.rs (Origin/CSRF, Cookie/X-Pad-Token, RateLimiter) · validate.rs (ParsedJsonBody, safe int)
│   ├── routes/                   # mod.rs (router, middleware stack, WS upgrade, static/cache) · auth · pads · trash · files · invitations · convert · health · write_access
│   ├── services/                 # pad_service · file_service · invite_service · convert_service · version_service · write_access_service · storage_quota
│   ├── db/                       # mod.rs (schema, migrations, store.json import, boot quick_check) · pads · files · revisions · pad_file_refs · revoked_tokens · users · invitations · write_grants
│   ├── convert/                  # worker.rs (`convert-worker` CLI + Unix RLIMIT_AS) · archive (ZIP/ZIP64 bomb guard) · pdf · docx · xlsx · pptx · html · csv_table · image
│   ├── utils/                    # auth · client_ip · crypto (Node-compatible scrypt + HMAC) · dmp (UTF-16 DMP) · file · ot_rebase · pad_title
│   └── ws/                       # mod.rs · connections.rs (WsHub + WsCloseSignal) · broadcast.rs · close.rs · handlers.rs · validate.rs
├── public/                       # Unchanged v1.x vanilla JS + ES Modules frontend & minimal PWA
│   ├── index.html · manifest.json · icon.svg · sw.js · style.css · app.js
│   ├── js/                       # core, text-sync, ws, server, pads, organizer, editor-ux, history, router, files, search, preview, ...
│   └── vendor/                   # Self-hosted globals (diff-match-patch, marked, DOMPurify 3.5.1, hotkeys-js, alloy_finger)
├── tests/                        # Rust integration & unit tests (52 total)
│   ├── common/mod.rs             # TestServer harness (random port + temp DATA_DIR)
│   ├── core_api.rs               # Auth, smoke, FTS5, ACL, legacy store.json migration (5)
│   ├── review_regressions.rs     # Parity, security, WS, convert-worker, converters & verify-restore regressions (29)
│   ├── revisions_trash_files.rs  # Revisions, trash, files ACL/convert, binary lifecycle & backup CLI (4)
│   ├── security_and_ws.rs        # CSRF, rate limit, invitations, write gate, WS OT/limits (5)
│   └── unit.rs                   # Crypto, config, converters, DMP/OT, backup exit codes (9)
├── scripts/                      # deploy.sh · backup.sh · restore.sh · backup-drill.sh (bash + curl, zero Node dependency)
├── docs/                         # DEPLOYMENT.md · screenshots/ · v1.x design & audit archives
├── .github/workflows/ci.yml      # Rust CI: fmt/clippy/bash -n, cargo test --locked, docker, backup-restore drill
├── Dockerfile                    # Multi-stage rust:1-slim-bookworm -> debian:bookworm-slim (non-root, curl healthcheck)
├── docker-compose.yml            # Compose + Caddy; mem_limit: 1024m, cpus: 1.5
├── Caddyfile                     # Reverse proxy + automatic HTTPS
├── .env.example
├── README.md / README.en.md      # Bilingual project landing pages
├── CHANGELOG.md                  # Full release history (v2.0.0 + v1.x)
├── SECURITY.md / CONTRIBUTING.md
└── data/                         # Runtime data (SQLite store.db + uploads under files/)
```

## Build, Test & Run

```bash
cargo run                         # Dev server (defaults to PORT=8000, DATA_DIR=./data)
cargo fmt --check                 # Formatting gate
cargo clippy --all-targets -- -D warnings
cargo test --locked               # All 52 unit + integration tests
cargo build --release --locked    # Produces target/release/comark-notepad (~15 MB)
bash -n scripts/*.sh              # Ops script syntax check
```

CLI subcommands built into the same binary (dispatched synchronously in `src/main.rs` before Tokio starts):
- `comark-notepad backup` — online SQLite backup API + full `PRAGMA integrity_check` + upload existence/size check (exit `0` ok / `1` unsound / `2` missing or mismatched upload).
- `comark-notepad verify-restore <incoming_dir>` — read-only validation of `<incoming>/store.db.tmp` (`integrity_check`, schema `pads`/`users`/`files`, safe upload filenames, exact sizes; exit `0`/`1`).
- `comark-notepad convert-worker` — single-threaded conversion worker reading `COMARK_CONVERT_*` env vars, enforcing Unix `RLIMIT_AS` before reading input (exit `0` ok / `10` unsupported / `11` input error / `12` failed).

## Key Architecture Invariants

- **Middleware order (`src/routes/mod.rs`)**: outer-to-inner under `/api`: `general_rate_limit_middleware` → `delete_rate_limit_middleware` → `api_method_compat_middleware` (`OPTIONS` 200 with `Allow`, `405` → JSON `404`) → `json_body_middleware` (`ParsedJsonBody`) → `authenticate_middleware` → `db_integrity_gate`. Rate-limit and CSRF checks must run before JSON object validation; handlers call `extract_json_object()` after auth/write-access/unlock checks.
- **Multi-header parsing**: HTTP/2 clients may split `Cookie` and `X-Pad-Token` across multiple header lines. Always use `parse_cookies_from_headers(&HeaderMap)` and `extract_pad_tokens(&HeaderMap)` (`get_all`).
- **Write-access gate (`WRITE_ACCESS_MODE=gated`)**: All 14 HTTP write paths + WS `patch` enforce `require_write_access` (`DELETE /api/invitations/:token` remains intentionally exempt).
- **WebSocket reliability (`src/ws/`)**:
  - Upgrades are accepted on `/` and any non-`/api` path with `max_message_size`/`max_frame_size` set to `config.json_body_limit` (2 MiB).
  - Locked-pad `auth` handshake handles `Ping`/`Pong` frames before timeout.
  - Close signals travel over a dedicated non-droppable `watch::Sender<Option<WsCloseSignal>>` checked with `biased;` ahead of the outbound `mpsc` queue. Use `ClientHandle::safe_close()`, `send_and_close()` (for `write-denied` before `Close(4405)`), or `terminate()`; close reasons are truncated to <= 123 UTF-8 bytes.
- **Document conversion isolation (`src/services/convert_service.rs`, `src/convert/`)**:
  - Production spawns `convert-worker` with `kill_on_drop(true)` and cleans `.md.part` via `TempOutputGuard`. `ActiveConvertGuard` stays in the parent future and drops immediately on timeout/error/cancel.
  - Archive guard (`src/convert/archive.rs`) parses ZIP + ZIP64 EOCD/Locator/extra fields and enforces declared-size and streaming decompression caps bounded by `CONVERT_MAX_BYTES`.
- **Upload drain & file downloads**:
  - Early-rejected multipart uploads (`403`/`404`/wrong field) drain bounded trailing bytes (`256 KiB`) to avoid TCP RST/`EPIPE` on HTTP/1.1 clients.
  - `GET /api/files/:id` enforces an allowlist of download MIME types, `CSP: sandbox`, `Cache-Control: private, no-store`, `Accept-Ranges: bytes`, single-range `206`/`416`, `ETag`, `Last-Modified`, and `304`.
- **SQLite integrity & degraded mode**:
  - `PRAGMA quick_check` runs before enabling WAL. On failure, boot enters degraded read-only mode (non-GET/HEAD/OPTIONS return `503 DB_INTEGRITY`, WS `patch` closes `1013`), while `session.restore_from_store()` still attempts to load persisted `revoked_tokens`.
  - Keep `WHERE deleted_at IS NULL` in all user-facing `pads` reads and `reconcile_search_index()`.
  - `/api/health` never touches SQLite; `/api/health/ready` checks DB connectivity and boot integrity verdict.
- **Compatibility with v1.x**: Preserve `scrypt` (`N=16384, r=8, p=1, dkLen=64`), HMAC-SHA256 session cookie format, UTF-16 DMP/OT coordinate semantics, `U+E000`/`U+E001` FTS snippet delimiters, `public/` vanilla JS + PWA contract, and `serde_json` `preserve_order`.

## Constraints — Do NOT

- Do NOT add frontend frameworks or build steps; keep `public/` vanilla JS/ES Modules and self-hosted `public/vendor/`.
- Do NOT reintroduce Node.js runtime dependencies into `Dockerfile`, `scripts/`, or CI.
- Do NOT run untrusted file conversions inside the main Tokio server process when `convert_worker_exe` is available.
- Do NOT access `db` directly for write authorization checks inside routes without going through services and `require_write_access` / `require_pad_unlock`.
- Do NOT accept pad unlock tokens in query strings (`?padToken=`).
- Do NOT add DB queries to `/api/health`.
- Do NOT use `deploy.resources.limits` in `docker-compose.yml` for single-host limits; keep service-level `mem_limit` and `cpus`.
- Do NOT commit secrets, `.env`, `target/`, or runtime `data/` files.

## Versioning & Releases

- Follow 3-part Semver (`MAJOR.MINOR.PATCH`). Update `Cargo.toml` (+ `Cargo.lock`), prepend `CHANGELOG.md`, and create an annotated tag `vX.Y.Z` on the release commit (`release: vX.Y.Z — summary`).
