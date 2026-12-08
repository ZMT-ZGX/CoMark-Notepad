# AGENTS.md

> Convention file for AI agents and human contributors. Describes repository layout, conventions, and the rules you must follow.

## Repository Layout

```
collab-notepad/
├── src/                          # Backend (TypeScript, CommonJS)
│   ├── server.ts                 # DI assembly, HTTP/WS startup, graceful shutdown
│   ├── app.ts                    # Express config, /api/search route
│   ├── config.ts                 # Env vars & constants
│   ├── types.ts                  # Core types + WsMessage union
│   ├── auth/                     # session.ts
│   ├── middlewares/              # auth · security · writeAccess · errorHandler
│   ├── routes/                   # auth · pads · trash · files · invitations · convert · health · writeAccess (+members)
│   ├── services/                 # padService · fileService · inviteService · convertService · versionService · writeAccessService
│   ├── db/                       # sqlite.ts (FTS5 + triggers, boot integrity check) · pads · files · revisions · padFileRefs · revokedTokens · users · invitations · writeGrants
│   ├── store/                    # DataStore facade
│   ├── validators/               # Zero-dependency schema validators
│   ├── utils/                    # crypto · auth · errors · file · logger · padTitle · clientIp · otRebase
│   └── ws/                       # connections · broadcast · index · handlers · validate · close
├── public/                       # Frontend (vanilla JS, zero framework, minimal PWA)
│   ├── index.html
│   ├── manifest.json             # Web App Manifest
│   ├── icon.svg                  # Vector app icon
│   ├── sw.js                     # Network-First App Shell Service Worker (never caches /api/*)
│   ├── js/                       # ES Modules
│   │   ├── core.js               # Shared state singleton + unlocked-only offline snapshots
│   │   ├── text-sync.js          # Patch send, OT rebase delta merge, jittered NACK retry, offline queue
│   │   ├── ws.js                 # WebSocket client
│   │   ├── server.js             # HTTP API client
│   │   ├── pads.js               # Pad tabs (pinning, folder/tags modal, context menu)
│   │   ├── organizer.js          # Organizer drawer (folder grouping, tag chips, backlinks)
│   │   ├── editor-ux.js          # Markdown toolbar, smart keybindings, [[ autocomplete, split preview
│   │   ├── history.js            # Revision-history + trash UI
│   │   ├── router.js             # Hash router: #/pad/<id> deep links + back/forward
│   │   ├── files.js              # File list · drag/paste/click upload
│   │   ├── search.js             # FTS5 + tag:/folder: search UI
│   │   ├── preview.js            # Markdown preview + TOC + [[wiki link]] hydration
│   │   ├── shortcuts.js          # Keyboard shortcuts
│   │   ├── invitation.js         # Invite/redeem
│   │   ├── modals.js             # Modal handlers
│   │   ├── export.js             # Export Markdown + beforeunload
│   │   ├── theme.js              # Theme toggle
│   │   ├── qr.js                 # QR code
│   │   ├── gestures.js           # Mobile gestures
│   │   ├── presence.js           # Online-members chips + 1-based cursor line badges
│   │   └── write-access.js       # Write-gate UI: banner, chip, passphrase modal, members panel
│   ├── vendor/                   # Browser globals (CommonJS → window.*)
│   │   └── diff_match_patch.js   # Patch-based sync library
│   └── style.css
├── convert-worker.js             # Worker thread: file → Markdown
├── bench/                        # run.js — performance benchmark (`npm run bench`; NOT a test, not in CI)
├── tests/                        # 86 integration tests (node --test against compiled dist/server.js)
│   ├── helpers.js                # Shared harness: spawnServer / stopServer / stopServerKeepData / installOriginFetch (prefers fresh dist/server.js, NOT a test file)
│   ├── identity.test.js          # Auth & access control (12)
│   ├── smoke.test.js             # Core API, WebSocket, org meta/PWA & R8 search regressions (18)
│   ├── revision.test.js          # Revision history: throttle, prune, preview, rollback (6)
│   ├── trash.test.js             # Trash: soft-delete zero-leak, restore integrity, TTL sweep (9)
│   ├── convert.test.js           # Worker conversion (11)
│   ├── write-access.test.js      # Write gate open/gated (5)
│   ├── security.test.js          # WS frames, proxy-aware WS limits, orphans, zip bombs, quotas, convert authz (13)
│   ├── concurrency.test.js       # baseVersion mandatory, WS origin, disjoint OT rebase, presence line (6)
│   ├── integrity.test.js         # Verified backups (incl. in-container staging) + boot-time DB integrity (6)
│   └── e2e/                      # Playwright E2E (30)
├── scripts/                      # Ops: deploy.sh (build+health+rollback) · backup.sh (verified snapshot) · restore.sh · backup-drill.sh · sqlite-backup.js
├── docs/                         # DEPLOYMENT.md · screenshots/ · batch-2026-12-titles-images-drill.md · revision-history-and-trash.md · performance-and-data-security-2026-12.md · competitive-analysis.md
├── SECURITY.md                   # Security policy & reporting SLA
├── CONTRIBUTING.md               # Contributor workflow & verification checklist
├── Dockerfile                    # Multi-stage (node:22-alpine digest-pinned, non-root)
├── docker-compose.yml            # Compose + Caddy; service-level mem_limit/cpus
├── Caddyfile                     # Reverse proxy + automatic HTTPS
├── .env.example
└── data/                         # Runtime (SQLite + uploads)
```

## How to Run

```bash
npm install
npm run dev                       # tsx watch mode (TypeScript, no build)
# or
npm run build && npm start        # production build

# Custom port
PORT=3000 npm start

# Docker
docker compose up -d
```

## Build, Test & Lint

```bash
npm run typecheck                 # tsc --noEmit
npm test                          # npm run build && node --test (86 tests)
npm run lint                      # ESLint (src/, public/app.js, public/js/, public/sw.js, convert-worker.js, scripts/)
npm run format                    # Prettier
npm run test:e2e                  # Playwright (requires build first)
npm run bench                     # Performance benchmark — same-machine before/after only; NOT a gate
```

- **Test framework**: **Node.js built-in** (`node:test` + `node:assert/strict`), NOT jest
- Tests spawn real server subprocesses on random ports with temp data dirs — the shared harness lives in `tests/helpers.js` (`spawnServer` / `stopServer` / `stopServerKeepData` / `installOriginFetch`); do not copy-paste new spawn blocks
- Worker tests use actual Worker threads with real file buffers
- All tests must pass (exit 0) before any change is considered complete
- **Regression tests for a fix must be shown failing on the unfixed code first** — "red, then green", not "green, assumed". For ops scripts, test the way the operator invokes them (`tests/integrity.test.js` pins where `backup.sh` stages the verifier): testing a script from inside the project tree once hid a bug that made every in-container backup fail

## Code Style & Conventions

- **No frontend framework** — vanilla DOM APIs, `$()` shorthand for `querySelector`
- **Frontend** is ES Modules (`import`/`export`)
- **Backend** is CommonJS (`require`/`module.exports`) compiled with `tsc`
- **Class services** typed with `import type` aliases; `export =` for default
- **Worker threads** for CPU-intensive conversion (never block main loop)
- **Atomic writes**: `db.transaction()` for SQLite writes
- **Error handling**: `try/catch` with `logger.warn/error`; API returns `{ error: string }`
- **Naming**: camelCase for functions/vars, PascalCase for classes, UPPER_SNAKE for constants
- **Security headers**: helmet with relaxed CSP (inline SVG favicon needs `unsafe-inline` style)
- **Browser libs** go in `public/vendor/` wrapped to expose `window.*` globals
- **State** is a single mutable singleton in `public/js/core.js` — the shape and every setter live there; other modules mutate values only through `state.setWriteAccess()` / `state.setAdminToken()` / `getPatchQueue`-style methods, never by assigning new fields
- **Socket closes are lint-enforced**: `no-restricted-syntax` in `eslint.config.mjs` rejects `ws.close(...)` everywhere except `src/ws/close.ts` — use `safeClose()`. The rule fires in the pre-commit hook (lint-staged) and in CI; it exists because the written rule alone was broken twice

## Architecture Notes

- **Session tokens**: HMAC-SHA256 in httpOnly cookies (`userId.timestamp.signature`), 30-day TTL
- **CSRF**: Origin header validation with private IP bypass for LAN clients
- **Pad access**: 3-tier — public (`ownerUserId=null`), private (owner+invited), legacy (admin-only)
- **Pad unlock tokens**: bearer tokens for password-protected pads; **header only** (`X-Pad-Token`, comma-separated multi-token OK). Never put unlock tokens in query strings (access/proxy logs). Shared helpers: `extractPadTokens` / `hasValidUnlockToken` in `middlewares/security.ts`; client: `padAuthHeaders()` in `public/js/core.js`
- **WebSocket**: per-pad rooms, 30s ping/pong heartbeat, per-IP connection limit (10) keyed by `resolveClientIp` (`src/utils/clientIp.ts` — the raw `upgrade` request never passes through Express, so `trust proxy` does not reach it; it applies `TRUST_PROXY_HOPS` itself and normalises IPv6 to /56 with `express-rate-limit`'s `ipKeyGenerator`. A header with fewer addresses than trusted hops is distrusted and falls back to the socket address); locked pads auth via first message `{ type: 'auth', padToken }`; every `applyPatch` re-validates `ws.unlockToken` (close **4403** if invalid). Sockets are counted from the `connection` event (pending) through `finalizeConnection` (live) so the 1.5s auth window can't be used to stack invisible connections. **Every close goes through `safeClose()` (`src/ws/close.ts`)** — `ws` throws a synchronous RangeError on reasons longer than 123 bytes, and an uncaught throw from inside a ws listener trips the process-level `uncaughtException` net (`server.ts`), which shuts the whole instance down; never call `ws.close()` directly
- **Write access gate** (`WRITE_ACCESS_MODE=gated`): all write paths run through `requireWriteAccess(writeAccessService)` (factory in `middlewares/writeAccess.ts`; admin check resolved per-request internally) + WS re-check on every patch (`4405`). Locked: 14 HTTP + 1 WS = 15 write paths (incl. pad rename, revision restore, trash restore, trash purge; `DELETE /api/invitations/:token` stays exempt so users can always revoke their own invites) — a new write endpoint without the gate is a security bug. Client UI: banner (read-only), writable chip (remaining days + release), header invite/members/profile buttons, and memory-only `X-Admin-Token` in `public/js/write-access.js`
- **Patch sync**: `diff-match-patch` over WS; per-pad shadow (`lastSyncedText`) + single in-flight op; pad-scoped offline queue in localStorage; clients send `baseVersion` on every patch and the server nacks on mismatch. **`baseVersion` is MANDATORY on both write paths** (WS `patch` and HTTP `PUT/POST /:id/text`): a write that omits it is rejected (WS → `patch-nack`; HTTP → `409` conflict) instead of being applied against whatever the server currently holds. It used to be optional with the check skipped when absent, which made the concurrency control opt-in — any client could disable it by omitting one field and silently clobber a concurrent edit. Regression tests: `tests/concurrency.test.js` **One diff-only frame per edit** — `patch-ack` returns only `{textVersion, seq}` and the broadcast `patch` frame carries only the diff (the receiver rebuilds the body via `patch_apply` on its shadow; HTTP resync covers apply failures). Never put a full body back into these frames: acking a patch implies the server body equals the sender's `sentText`, and echoing bodies costs a full serialization per keystroke per peer. **Three delivery invariants** (`public/js/text-sync.js`, `public/js/ws.js`): (1) each WS patch carries a session-scoped `operationId` (`sessionStorage` instance ID + `padId` + seq) for in-memory idempotent retry deduplication (reset on server restart); (2) offline queuing (`enqueuePatch`) never advances `lastSyncedText` — only authoritative ACK/nack/remote patch/GET advances it — and queued offline diffs only flush after WS `hello` succeeds; (3) HTTP fallback tags every request with a monotonic per-pad `requestToken` so stale responses after `switchPad` are discarded.
- **Presence**: `{type:'presence'}` / `{type:'presence-request'}` frames are relay-only — the server stores nothing and runs no timeouts; per-connection 400ms relay throttle, removal via close broadcast + 35s client-side staleness prune. Chips live in `public/js/presence.js`; remote caret overlay in the textarea is deliberately NOT implemented (plain textarea can't host caret overlays)
- **Editor writes**: always go through `setEditorText()` in `text-sync.js` so the caret is mapped across the diff; never assign `textarea.value` while an IME composition is active (see below)
- **FTS5 search**: `pad_search` virtual table (trigram) + insert/delete triggers only — the per-update trigger was removed in favour of a **throttled per-pad sync** (`FTS_SYNC_DEBOUNCE_MS`, default 1200ms; batched flush in `db/pads.ts`, boot-time `reconcileSearchIndex()`, shutdown `flushSearchSyncNow()`). The pads row itself is written synchronously on every edit — do not "optimize" this into a write debounce (tests SIGKILL the server; only the index may lag). Search may trail edits by up to the debounce window; `/api/search` with access filtering + unlock gating; snippet delimiters are private-use `U+E000`/`U+E001` (client escapes then restores `<mark>`) — never raw HTML from FTS
- **File conversion**: in-worker with configurable heap (`CONVERT_WORKER_HEAP_MB`, default 512MB) and concurrency (`CONVERT_MAX_CONCURRENT`, default 3), 60s timeout; default **100MB** (`CONVERT_MAX_BYTES`). Heavy parsers (`mammoth` / `pdf-parse` / `read-excel-file` / `turndown` / `adm-zip`) are lazy-loaded per format, and standalone `ArrayBuffer` inputs are transferred via `transferList` (zero-copy handoff) when unpooled. Peak memory stays bounded by concurrency × worker heap + `buffer` (cloning only when pooled). **Archive guard is two-layer** (`assertSafeArchive` in `convert-worker.js`): declared-size pre-flight + streaming decompression verification (zlib pipe, cumulative cap, chunks discarded) — `CONVERT_MAX_BYTES` is injected via `workerData.maxBytes`, so both layers move with the config. The read-excel-file grandchild worker is unreachable — never assume `resourceLimits` bounds it; the archive guard does
- **Conversion semantics benchmark** — `convert-worker.js` is hand-written (mammoth / pdf-parse / read-excel-file / turndown), and its per-format behaviour is benchmarked against **microsoft/markitdown** (the project briefly used `markitdown-ts`, removed in 46bfced). When markitdown ships fixes, port the RELEVANT ones to the worker (behavior + worker tests mirroring the upstream assertions), and record the per-item verdict in CHANGELOG. Do NOT re-add a markitdown dependency — the npm TS port is stale; the reference is the Python repo. `npm outdated` guards the converter's own libraries
- **Aggregate storage quotas**: `MAX_STORAGE_BYTES` (instance) / `MAX_STORAGE_BYTES_PER_USER` (account) are checked **before** the upload rename (`fail()` cleans the `.part`); a rejected upload must leave nothing on disk
- **Health probes**: `/api/health` is **liveness only — it must never touch the database** (Docker restarts the container after repeated failures, so a busy SQLite checkpoint must not kill a healthy process). `/api/health/ready` is readiness: it queries SQLite and returns `pads` / `files`, 503 if the DB is unreachable **or failed the boot-time integrity check**
- **Database integrity & verified backups** (`docs/performance-and-data-security-2026-12.md` §4.1 S5 / S6 / S10): `sqlite.open()` runs `PRAGMA quick_check` before setting WAL (≈0.2 ms/MB) and caches the verdict (`sqlite.getIntegrity()`). On failure the instance boots into a **degraded read-only mode** — no schema migration or index rebuild, `non-GET /api` → 503 `{ code: 'DB_INTEGRITY' }`, WS `patch` → close 1013 without applying; reads keep working. Do not "fix" this into a boot loop or a silent repair. Backups: `scripts/sqlite-backup.js` re-opens the snapshot and runs a full `integrity_check`, then checks every `files` row against disk — exit 1 (snapshot unsound), 2 (uploads the LIVE db still references are missing), 0 otherwise (a file deleted after the snapshot is not a loss). `backup.sh` stages the verifier under the data volume (`/app/data/backups/`) because Node resolves `require` from the SCRIPT's directory — from `/tmp` it cannot see `/app/node_modules`, which made every in-container backup fail from v1.2.0 to v1.3.x — and an EXIT trap removes the staged snapshot/archive/verifier on every outcome, so a failure that repeats nightly cannot fill the volume
- **Container limits**: `docker-compose.yml` must use service-level `mem_limit` / `cpus`. `deploy.resources.limits` is only honoured in Swarm mode or with `--compatibility` — on a single self-hosted box it silently does nothing
- **Logging**: production logs are JSON (pino) with `cookie` / `authorization` / `x-pad-token` / `password` / `token` / `passphrase` / `adminToken` redacted via `redact`. Pad unlock tokens are long-lived bearer credentials — never let them reach the log stream
- **Revision history + trash** (`docs/revision-history-and-trash.md`): every successful text write may land a full-body snapshot in `pad_revisions` — throttled by `REVISION_SNAPSHOT_INTERVAL_MS` (default 5 min) OR `REVISION_MAX_VERSION_GAP` (default 50 versions), capped by `MAX_REVISIONS_PER_PAD` (50; the first-version anchor survives pruning). Snapshots are written by `versionService.maybeSnapshot/forceSnapshot` from `padService` — do not call `db.revisions` from routes. They land through `store.writeSnapshot(rev, MAX_REVISIONS_PER_PAD)`: insert + prune + throttle bookkeeping in ONE transaction, with the in-memory bookkeeping cache synced only AFTER the commit (a cache updated inside the transaction can run ahead of a rolled-back row and make the next write skip a snapshot that was never stored). `maybeSnapshot` is best-effort — the text write it follows has already committed, so a snapshot failure is logged, never thrown (throwing would withhold the ack of an edit that was in fact saved). Trashed pads do not count toward `MAX_PADS` (`pads.count()` filters `deleted_at IS NULL`; the ceiling still binds on live pads). `DELETE /api/pads/:id` is a SOFT delete (`pads.deleted_at`): FTS row removed explicitly (the `pad_ad`/`pad_frd` triggers only fire on physical DELETE), `pad_file_refs` edges and revisions deliberately KEPT so a restore is byte-identical; unlock tokens are cleared. Physical purge (trash `DELETE /api/trash/:id` + hourly TTL sweep riding the file-TTL timer) removes files, refs and history via the triggers/cascade. Every user-facing read path filters `deleted_at IS NULL` — `reconcileSearchIndex()` MUST keep that WHERE clause or a reboot re-indexes trashed bodies (silent leak, pinned by tests). Rollback (`POST /api/pads/:id/revisions/:rid/restore`) requires `canManagePad` + a mandatory `baseVersion` (409 with zero side effects on mismatch) and takes forced pre/post snapshots. Trashed pads are invisible everywhere: state/search/detail 404, WS 4404 — including their attachments (`downloadFile` 404s while trashed; bytes stay on disk until purge).
- **Search** (`/api/search`): the route is one line over `padService.search` — keep query assembly out of routes. The service first resolves the pads that are accessible **and unlocked** for the caller and pushes that set into SQL (`id IN (...)`), so **the permission filter precedes the 20-result cap** (`SEARCH_RESULT_LIMIT`): capping first and filtering afterwards hides a user's own pads behind other people's higher-ranked results. Tokens ≥3 unicode chars go through FTS5 MATCH (trigram already gives substring semantics; FTS5 prefix syntax `tok*` matches NOTHING under trigram — do not "fix" it back). Tokens of 1–2 chars (common 2-char CJK words) cannot be represented by trigram and filter via LIKE over `pad_search` (`db/pads.ts searchPadsLike`, bounded by MAX_PADS); a mixed query folds the LIKE terms into the MATCH statement so the two halves AND. Both paths share the same U+E000/U+E001 snippet pipeline (LIKE path builds snippets manually via `likeSnippet`). A purely numeric `q` prepends a `{id, kind:'pad-id'}` direct hit when the pad is accessible.
- **File lifecycle**: TTL cleanup deletes files past `FILE_TTL_HOURS` **only when no pad body references them** — the reference check reads the `pad_file_refs` junction (`db/padFileRefs.ts`, refreshed on the same debounced flush as FTS + rebuilt at boot; the sweep drains the pending flush first, so a reference added inside the debounce window still protects its file). The junction preserves the bare `files/<id>` substring semantics exactly — deleting a referenced attachment leaves a broken image/link, so the needle errs safe. Do NOT turn the sweep's reference check back into a per-candidate `pads.text` scan. All unlink/write paths are `fs.promises`; uploads stream to a `.part` sibling and `rename` into place, so never write uploads directly to their final name
- **WAL + busy_timeout=5000 + synchronous=NORMAL**: SQLite concurrency/durability hardening. NORMAL is deliberate — every keystroke commits, and FULL would fsync the WAL per keystroke; NORMAL trades at-most "lose the last commits on power loss" (never corruption). Keep it unless you can quantify the cost of reverting. There is deliberately NO `cache_size` / `mmap_size` / `temp_store`: measured with `npm run bench` — no win, +2–3 MB RSS. Do not port them back from SiYuan without a bench row that proves otherwise
- **Performance method**: measure first. `npm run bench` (`bench/run.js`, same machine + same Node, before/after) is the only accepted evidence for a performance change; a change with no measurable win is reverted, not kept on intuition. Kept: `getState` queries only the files of accessible + unlocked pads through `idx_files_pad_created` (`findFilesByPadIds` / `findWithoutPad` — do not go back to `findAllFiles()` + filter), and broadcast frames are encoded once per frame (`Buffer`) and sent with `{ binary: false }` (browsers would receive a `Blob` otherwise). The hot path is not the language runtime: keystroke round-trip p50 is 0.10–0.19 ms up to a 90KB body, which is why a rewrite is not on the table (`docs/performance-and-data-security-2026-12.md` §5 lists the triggers that would reopen that question)
- **Shutdown order**: SIGTERM/SIGINT drain first (`db.pads.flushSearchSyncNow()` → `safeClose` all WS → `server.close()` + `closeIdleConnections()`), and SQLite closes **only** inside the drain callback (`db.close()` — closing it before the drain turns every in-flight request into a 500). `unhandledRejection` is logged and survived; `uncaughtException` drains and exits non-zero. Async side tasks (TTL sweep etc.) must `.catch` at the timer, not rely on the net
- **DB migration**: SQLite-first; legacy `store.json` auto-imported with backup, and imported BEFORE the derived indexes (FTS, `pad_file_refs`) are rebuilt. Rebuilding first leaves a migrated instance with no file-ref edges, and the first TTL sweep then deletes attachments that pad bodies reference

## Constraints — Do NOT

- Do NOT use `jest` — this project uses `node --test`
- Do NOT add a frontend framework (React, Vue, etc.) — vanilla JS only
- Do NOT add new backend router files outside `src/routes/`
- Do NOT access `db` directly from route handlers — go through `padService` / `fileService` / etc.
- Do NOT load diff-match-patch from a CDN — use `public/vendor/diff_match_patch.js`
- Do NOT silently swallow patch failures — log with `logger.warn` and either reject or fall back
- Do NOT skip access checks on new endpoints — always run through `canAccessPad()`
- Do NOT accept pad unlock tokens from query strings (`?padToken=`) — header only
- Do NOT render FTS snippets as HTML without escaping; do NOT reintroduce literal `<mark>` delimiters from SQLite `snippet()`
- Do NOT use FTS5 prefix syntax (`"tok*"`) in `/api/search` — under the trigram tokenizer it silently matches NOTHING; short tokens (1–2 chars) must go through the LIKE fallback (`searchPadsLike`), ≥3-char tokens through plain MATCH phrases
- Do NOT include revision `text` in the list endpoint (`GET /api/pads/:id/revisions` returns metadata + charCount only; bodies flow through the per-revision preview endpoint)
- Do NOT drop the `WHERE deleted_at IS NULL` clause from `reconcileSearchIndex()` or any user-facing pads read — that clause is the trash zero-leak contract (see Revision history + trash above)
- Do NOT add offline queue entries with a global key — namespace by `padId`
- Do NOT grow the offline queue beyond one entry per pad — coalesce shadow → latest text (a per-keystroke chain blows the ~5MB localStorage quota and silently loses edits)
- Do NOT assign `textarea.value` directly or send patches while an IME composition is active — use `setEditorText()` and let `endComposition()` reconcile
- Do NOT re-add a second broadcast in `applyPatch` (e.g. `text-update` alongside `patch`) — it doubles outbound body for zero client benefit
- Do NOT add database queries to the `/api/health` liveness endpoint — it exists to prove the *process* is alive; anything DB-backed belongs in `/api/health/ready`
- Do NOT use `deploy.resources.limits` in `docker-compose.yml` for single-host deployment limits — it is ignored outside Swarm/`--compatibility`; use service-level `mem_limit` / `cpus`
- Do NOT raise `CONVERT_MAX_CONCURRENT` without raising the container `mem_limit` proportionally (peak = concurrency × `CONVERT_WORKER_HEAP_MB`)
- Do NOT read `process.env` directly in `app.ts` for config — parse it in `config.ts` so malformed values fall back consistently
- Do NOT modify the `state` shape outside `public/js/core.js` — other modules assign values only through core.js setters (`setWriteAccess`, `setAdminToken`, `setPatchQueue`, ...)
- Do NOT call `ws.close()` directly anywhere in the server — route every close through `safeClose()` (`src/ws/close.ts`); a long reason throws a synchronous RangeError and kills the process (ESLint-enforced: only `src/ws/close.ts` may call it)
- Do NOT add a write endpoint without the `requireWriteAccess` gate — 14 HTTP + 1 WS = 15 write paths are locked in gated mode (`DELETE /api/invitations/:token` is intentionally exempt)
- Do NOT key an IP-based limit on `req.socket.remoteAddress` — behind a proxy every client IS the proxy (it collapsed the whole site into one 10-socket WS bucket). Use `resolveClientIp` / `clientIpKey` (`src/utils/clientIp.ts`)
- Do NOT cap search results before the permission filter — resolve the accessible + unlocked pad ids first and push them into SQL; a `LIMIT` applied first hides the caller's own pads behind other people's results
- Do NOT stage the in-container backup verifier outside the app directory (`docker cp` into `/tmp`) — Node resolves `require` from the script's own directory, so from `/tmp` it cannot see `/app/node_modules`; `/app/data/backups/` is pinned by `tests/integrity.test.js`
- Do NOT add an "everyone configures this" optimisation (SQLite `cache_size` / `mmap_size` / `temp_store`, …) without a `npm run bench` before/after on the same machine — those three were measured and reverted
- Do NOT let the instance keep writing to a database that failed the boot-time integrity check, and do NOT turn that check into a boot loop or a silent repair — the degraded read-only mode is the deliberate middle ground
- Do NOT commit secrets, `.env` files, or API keys

## Environment Variables

See `.env.example`. Key vars:
- `SESSION_SECRET` — required in production (HMAC signing key)
- `PUBLIC_ORIGIN` — CSRF origin check (falls back to localhost/LAN)
- `ADMIN_TOKEN` — global pad management
- `MAX_PADS` — max active (non-trashed) pads allowed on server (default 50, hard ceiling 500; trash limit = `2 * MAX_PADS`)
- `DATA_DIR` — data directory path (default: `./data`)
- `PORT` — server port (default: 8000)
- `WRITE_ACCESS_MODE` — `open` (default) / `gated`; gated = read-only without a grant
- `WRITE_PASSPHRASES` — comma-separated `<phrase>[:<days>]` redeemable for a 7-day (default) grant
- `WRITE_GRANT_TTL_DAYS` / `WRITE_GRANT_RENEW_THRESHOLD_DAYS` — grant TTL & sliding-renewal threshold (defaults 7 / 5)
- `WS_ALLOW_NO_ORIGIN` — `true` admits WS clients that send no Origin header (non-browser/scripted clients); server fails closed otherwise
- `MAX_STORAGE_BYTES` / `MAX_STORAGE_BYTES_PER_USER` — aggregate storage quotas (defaults 2GB / 512MB)
- `FILE_TTL_HOURS` — file TTL (default 72); referenced files never expire
- `FTS_SYNC_DEBOUNCE_MS` — FTS index per-pad throttle (default 1200)
- `TRASH_TTL_DAYS` — trash retention before the sweep purges a soft-deleted pad (default 30)
- `REVISION_SNAPSHOT_INTERVAL_MS` / `REVISION_MAX_VERSION_GAP` / `MAX_REVISIONS_PER_PAD` — snapshot throttle & ceiling (defaults 300000 / 50 / 50)
- `CONVERT_MAX_BYTES` — max file size for Markdown conversion (default: 100MB); also caps archive decompression
- `CONVERT_TIMEOUT_MS` — conversion timeout (default: 60000)
- `CONVERT_MAX_CONCURRENT` / `CONVERT_WORKER_HEAP_MB` — conversion concurrency & per-worker heap (defaults 3 / 512). Raise concurrency only after raising the container `mem_limit` by the same multiple of the heap
- `TRUST_PROXY_HOPS` — proxy hops trusted for `X-Forwarded-For` (default 0). **Set to 1 behind Caddy/Nginx**: at 0 every request looks like it comes from the proxy, collapsing the HTTP rate limiter and the per-IP WebSocket cap into one shared bucket (the WS cap applies it through `src/utils/clientIp.ts`). Only set it when the app really is behind a proxy — a client that reaches the app directly could otherwise spoof the header for a bucket of its own. Parsed once in `config.ts`; do not read `process.env` directly in `app.ts`
- `LOG_LEVEL` — pino level (default `info`)
- `MAX_WS_CONNECTIONS` / `MAX_WS_CONNECTIONS_PER_IP` / `WS_PATCH_WINDOW_MS` / `MAX_WS_PATCHES_PER_WINDOW` — WebSocket limits (defaults 1000 / 10 / 60000 / 120)

## Versioning & Releases

- **Semver 三段**（`MAJOR.MINOR.PATCH`）——四段版本号（如 `1.2.4.1`）不是合法 semver，npm 工具链会拒绝。新增用户可见功能 → MINOR；纯修复 → PATCH；破坏性变更（协议收紧导致外部客户端必须改动的）→ MAJOR 并在 CHANGELOG 顶部显式标注行为变更。
- **CHANGELOG 的每个版本必须有附注 tag** `vX.Y.Z`，指向该版本最后一个提交；发版提交格式统一为 `release: vX.Y.Z — 摘要`。发布 = CHANGELOG 节 + `package.json`/lockfile 版本号 + tag，三者缺一即未完成。
- **版本号一经 tag 不复用、不重排**。历史遗留（有意保留，勿"修复"）：`1.2.1` / `1.2.2` 被跳号；`v1.0.1` / `v1.0.2` 无 tag——早期模块化重构以批量 "summary" 提交落地（2026-06-29），无法可靠定位发布点，不做猜测性回溯标注；`v1.1.0`–`v1.2.3` 的 tag 为 2026-09-06 按 CHANGELOG↔提交映射回溯补标。

## Definition of Done

A change is complete when:
1. All code changes are saved to files
2. `npm run typecheck` passes (0 errors)
3. `npm test` passes with exit code 0 (86/86) and `npm run test:e2e` passes (30/30)
4. `npm run lint` passes with no new warnings
5. If security-related: verify CSRF, auth, CSP, and unlock-token header-only behavior
6. If frontend: verify in browser at relevant breakpoints (desktop + mobile)
7. If public API: document in README.md and CHANGELOG.md
8. If performance-related: `npm run bench` before/after on the same machine — no measurable win means revert, and record the negative result
9. If a bug was fixed: its regression test was shown failing on the unfixed code first
