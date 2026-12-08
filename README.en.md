# CoMark-Notepad

> **Co**llaborative + **Mark**down — Lightweight, self-hosted, LAN-first real-time collaborative notepad with attachment sharing and document-to-Markdown conversion.

[简体中文](README.md) | **English**

[![CI](https://github.com/ZMT-ZGX/CoMark-Notepad/actions/workflows/ci.yml/badge.svg)](https://github.com/ZMT-ZGX/CoMark-Notepad/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Node](https://img.shields.io/badge/node-%3E%3D22.3-brightgreen)](package.json)
[![Release](https://img.shields.io/github/v/tag/ZMT-ZGX/CoMark-Notepad)](https://github.com/ZMT-ZGX/CoMark-Notepad/tags)

Open a browser and start writing immediately — no account sign-up, no cloud dependency, and zero frontend build steps. Built for local networks, study groups, and small self-hosted teams.

---

## Why CoMark?

Most self-hosted note apps are either heavyweight stacks (requiring PostgreSQL, Redis, and complex rich-text CRDT servers) or barebones scratchpads without file sharing, access control, or revision recovery. **CoMark sits cleanly in the middle:**

- **Single process + SQLite**: Runs on Node.js 22.3+ and `better-sqlite3` (WAL + FTS5). Start developing with `npm run dev`, or deploy to production with Docker Compose + Caddy automatic HTTPS.
- **LAN-first, offline-ready & minimal PWA**: Every frontend vendor asset (`diff-match-patch`, `marked`, `DOMPurify 3.5.1`, `hotkeys-js`) is self-hosted under `public/vendor/`. A zero-dependency App Shell Service Worker and unlocked-only body snapshots keep unlocked notes readable and editable offline (strictly bypassing `/api/*` and never caching locked pads), while queued edits flush in order on reconnect.
- **Built-in document conversion**: Convert uploaded PDF, DOCX, XLSX, PPTX, HTML, CSV, JSON, XML, YAML, and image metadata into Markdown inside isolated Worker threads — no Python runtime or external API required.

---

## Screenshots

| Desktop Split Preview & Toolbar | Organizer Drawer, Tags & Backlinks |
| :---: | :---: |
| ![Desktop Split Preview](docs/screenshots/desktop-split.png) | ![Organizer Drawer & Backlinks](docs/screenshots/desktop-organizer.png) |

<details>
<summary>Mobile Responsive Editor (390px breakpoint)</summary>

<p align="center">
  <img src="docs/screenshots/mobile-editor.png" alt="Mobile Editor UI" width="360" />
</p>

</details>

---

## Key Features

### Real-time Collaboration, Disjoint OT Sync & Organization
- **Multi-Pad Tabs, Pinning & Organizer Drawer** — Create, switch, pin (★ priority ordering), group into folders, and attach up to 8 tags per pad (configurable `MAX_PADS`, default 50, cap 500). Use the slide-over Organizer Drawer (`Ctrl/⌘ + Shift + O`) for folder grouping, tag filter chips, and bidirectional `[[wiki links]]` backlinks. Locked pads strictly hide title, folder, tags, pinning, and files until unlocked.
- **Disjoint-Span OT Rebase & Cursor Line Presence** — WebSocket `patch` frames enforce mandatory `baseVersion` and automatically rebase non-overlapping stale edits on the server (`rebased: true`), while keeping hard conflict `patch-nack` (with 30–120ms jitter retry before HTTP fallback) on overlapping edits. Collaborator presence chips display live `L<line>` badges that jump directly to the collaborator's cursor line on click.
- **Markdown Toolbar, Smart Keybindings & Live Split Preview** — Compact formatting toolbar preserving native Undo/Redo (`execCommand`), smart `Tab`/`Shift+Tab` indent, auto-continuing lists/tasklists/quotes on `Enter`, selection wrapping, `Alt+↑/↓` line moves, `[[` wiki-link autocomplete, and a desktop (`>= 900px`) toggleable Split Preview (`Ctrl/⌘ + Shift + V`) with proportional scroll sync.
- **Hash Routing & Offline App Shell** — Deep links (`#/pad/<id>`, `#/trash`) plus zero-dep Web App Manifest & Network-First Service Worker.

### Full-Text Search & Markdown Preview
- **Dual-Path SQLite FTS5 Search** — Queries with 3+ characters use trigram `MATCH`; 1–2 character CJK/short tokens fall back to `LIKE`; numeric queries jump straight to matching pad IDs; supports `tag:` and `folder:` prefix filters. Permission and unlock checks run in SQL **before** the 20-result cap, with XSS-safe private-use snippet delimiters.
- **Live Snapshot Preview, Wiki Links & Image Attachments** — Preview any pad (`Ctrl/⌘ + Shift + P`) or `.md` attachment rendered through `marked` + `DOMPurify` with an auto-generated TOC and clickable `[[wiki links]]`. Pasted screenshots upload as pad attachments (falling back to inline `data:` URLs for small images when offline) and load via `fetch` with `X-Pad-Token` headers converted to auto-revoked `blob:` URLs.

### File Sharing & Document-to-Markdown Conversion
- **Streaming Uploads & Reference Protection** — Drag-and-drop, paste, or pick files up to **100 MB** via Busboy with UTF-8/Chinese filename support and instance/per-user storage quotas. Attachments referenced in pad bodies are protected from TTL cleanup via `pad_file_refs`.
- **Isolated Worker Conversion** — Converts **PDF, DOCX, XLSX, PPTX, HTML, CSV, TXT, LOG, JSON, XML, YAML** and **JPG / PNG / GIF** (dimensions + EXIF/tEXt metadata). Conversion behavior tracks [microsoft/markitdown](https://github.com/microsoft/markitdown) (synced through `v0.1.10`), with lazy-loaded format parsers, zero-copy `ArrayBuffer` worker transfers, and two-layer ZIP bomb verification.

### Security, Recoverability & Self-Hosting Ops
- **3-Tier ACL & Write-Access Gate** — Public, private (owner + invite links), and admin tiers. Set `WRITE_ACCESS_MODE=gated` for public deployments so visitors stay read-only until redeeming a passphrase (7-day sliding grant) or receiving a permanent admin grant (enforced across all **14 HTTP write routes** + WebSocket `patch` frames; revoking your own invitations stays allowed).
- **Per-Pad Passwords** — Unlock tokens travel strictly in `X-Pad-Token` headers or the initial WebSocket `auth` frame (never in query strings), with automatic secret redaction in Pino logs.
- **Revision History & 30-Day Trash** — Throttled full-body snapshots (keeping the initial v0 anchor forever) with read-only preview and `baseVersion`-checked rollback. Deleting a pad soft-deletes it for 30 days, preserving content, version numbers, attachment references, and password protection for byte-identical restoration.
- **Boot Integrity Checks & Verified Backups** — `PRAGMA quick_check` runs at startup (falling into degraded read-only mode on corruption). Ships `deploy.sh` (health-gated rollback), `backup.sh` (integrity-checked SQLite snapshot + attachment verification), `restore.sh` (atomic helper-container swap + WAL cleanup), and `backup-drill.sh` (exercised in CI on every push).

---

## Quick Start

### Local Development (No Docker Required)

```bash
git clone https://github.com/ZMT-ZGX/CoMark-Notepad.git
cd CoMark-Notepad
npm install
npm run dev
```

Visit `http://localhost:8000` (scan the terminal QR code or open the LAN URL from other devices on the same network).

### Production Deployment (Docker Compose + Caddy Auto HTTPS)

```bash
cp .env.example .env
# Required: SESSION_SECRET (openssl rand -hex 32) and PUBLIC_ORIGIN (https://yourdomain.com)
chmod 600 .env
# Replace the placeholder domain in Caddyfile with your own
$EDITOR Caddyfile

docker compose up -d --build
docker compose logs -f
```

Operations & verification scripts:

```bash
./scripts/deploy.sh --pull     # Backup -> build -> restart -> readiness gate (auto-rollback on failure)
./scripts/backup.sh            # Consistent SQLite backup + verified uploads archive
./scripts/restore.sh <stamp>   # Stop -> validate & restore atomically via helper container -> clear WAL -> start
./scripts/backup-drill.sh      # Isolated end-to-end Docker Compose backup & restore verification drill
```

See **[docs/DEPLOYMENT.md](docs/DEPLOYMENT.md)** for resource tuning, hardening checklist, troubleshooting, and non-Docker `systemd` setup.

---

## Collaboration & Architecture

```text
               Client A                  Server (Express + ws)               Client B
                  │                                │                              │
  typing ─── patch_make ───► WS {patch, baseVer}   │                              │
                  │                       applyPatch (SQLite WAL)                 │
                  │                                ├─── broadcast {patch} ───────►│
                  │         ◄── patch-ack {ver} ───┘                  patch_apply │
                  │                                                 mapCaret() ───▼
```

- **Durability, OT Merge & Indexing**: Pad text and organization metadata (`folder`, `tags`, `pinned`) commit synchronously to SQLite (`synchronous=NORMAL` + WAL). Stale WebSocket patches with strictly disjoint spans automatically rebase on the server (`rebaseDisjoint`), while overlapping edits keep NACK conflict protection with 30–120ms jittered retries; presence relays `L<line>` cursor lines. Derived indexes (`pad_search` and `pad_file_refs`) flush per pad on a debounce window (`1200ms` default) and reconcile at boot/shutdown.
- **Tech Stack**: Node.js 22.3+ · TypeScript · Express 5 · `better-sqlite3` · `ws` · `diff-match-patch` · Busboy · Helmet · Zero-dep Schema Validators · Vanilla HTML/CSS/ES Modules + Minimal PWA.

### Access Control Matrix

| Action | Public Pad (`ownerUserId=null`) | Private Pad (`ownerUserId=X`) | Admin (`X-Admin-Token`) |
|---|---|---|---|
| Read / Edit | Any authenticated user | Owner + invited users | All |
| Upload / Delete files | Any authenticated user | Owner + invited users | All |
| Rename / Organize / Lock / Rollback / Trash | Creator / Admin only | Owner | All |

> **Write-Access Gate (`WRITE_ACCESS_MODE=gated`)**: Visitors remain read-only until they redeem a passphrase (`POST /api/write-access/redeem`) or receive an admin grant, enforced on all **14 HTTP write endpoints** and every WebSocket `patch` (`DELETE /api/invitations/:token` stays exempt).

---

## Keyboard Shortcuts

| Shortcut | Action | Shortcut | Action |
|---|---|---|---|
| `Ctrl/⌘ + N` | New pad | `Ctrl/⌘ + F` | Filter files (outside editor) |
| `Ctrl/⌘ + S` | Force immediate sync | `Ctrl/⌘ + Shift + F` | Full-text search (`FTS5` + `tag:`/`folder:`) |
| `Ctrl/⌘ + E` | Export pad as Markdown | `Ctrl/⌘ + Shift + P` | Preview pad as Markdown |
| `Ctrl/⌘ + Shift + O` | Toggle Organizer drawer | `Ctrl/⌘ + Shift + V` | Toggle desktop Split Preview |
| `Ctrl/⌘ + B` | Bold toggle (in editor) | `Ctrl/⌘ + /` | Toggle task checkbox / list prefix |
| `Ctrl/⌘ + Shift + D` | Duplicate line(s) | `Alt + ↑ / ↓` | Move line(s) up / down |
| `Tab / Shift + Tab` | Indent / outdent | `Ctrl/⌘ + 1-9` | Switch to pad N |
| `Ctrl/⌘ + I` | Invite / redeem modal | `Ctrl/⌘ + L` | Set / change pad password |
| `Ctrl/⌘ + U` | Upload file | `Ctrl/⌘ + ,` | Cycle theme (auto/dark/light) |
| `Ctrl/⌘ + K` | Shortcuts help | `Esc` | Dismiss autocomplete / drawer / modal |

---

## Key Environment Variables

See [.env.example](.env.example) for the complete reference.

| Variable | Default | Description |
|---|---|---|
| `PORT` | `8000` | HTTP/WebSocket listen port |
| `SESSION_SECRET` | Auto-generated in dev | HMAC-SHA256 signing key (**required in production**) |
| `PUBLIC_ORIGIN` | `http://localhost:PORT` | Origin check anchor for CSRF protection (`https://...` in prod) |
| `ADMIN_TOKEN` | Unset | Global admin bearer token (`X-Admin-Token`) |
| `MAX_PADS` | `50` | Max active (non-trashed) pads allowed on server (hard cap `500`; trash limit = `2 × MAX_PADS`) |
| `DATA_DIR` | `./data` | SQLite database and uploaded files directory |
| `WRITE_ACCESS_MODE` | `open` (runtime) / `gated` (`.env.example`) | Set to `gated` to require a write grant for mutations |
| `WRITE_PASSPHRASES` | Unset | Comma-separated passphrases `<phrase>[:<days>]` |
| `TRUST_PROXY_HOPS` | `0` | Trusted reverse-proxy hops (`1` behind Caddy/Nginx for HTTP & WS limits) |
| `FILE_TTL_HOURS` | `72` | Retention for unreferenced uploaded files (hours) |
| `TRASH_TTL_DAYS` | `30` | Retention for soft-deleted pads before purge (days) |
| `MAX_STORAGE_BYTES` | `2GB` | Instance quota (paired with `MAX_STORAGE_BYTES_PER_USER`, 512MB) |
| `CONVERT_MAX_BYTES` | `104857600` | Max file size & archive decompression cap for conversion (100MB) |

---

## API Overview

| Group | Endpoints |
|---|---|
| **Auth** | `POST /api/auth/register` · `POST /api/auth/verify` · `GET/PATCH /api/auth/me` · `POST /api/auth/logout` |
| **State & Search** | `GET /api/state` · `GET /api/search?q=<terms>` |
| **Pads & Revisions** | `POST /api/pads` · `GET /api/pads/:id` · `PATCH /api/pads/:id` · `PUT/POST /api/pads/:id/text` · `DELETE /api/pads/:id` · `POST /api/pads/:id/password` · `POST /api/pads/:id/unlock` · `GET /api/pads/:id/revisions` · `GET /api/pads/:id/revisions/:rid` · `POST /api/pads/:id/revisions/:rid/restore` |
| **Trash** | `GET /api/trash` · `POST /api/trash/:id/restore` · `DELETE /api/trash/:id` |
| **Files & Convert** | `POST /api/upload` · `GET /api/files/:id` · `DELETE /api/files/:id` · `DELETE /api/files` · `GET /api/convert/capabilities` · `POST /api/convert/:fileId` |
| **Invites & Write Gate** | `POST /api/invitations` · `POST /api/invitations/redeem` · `DELETE /api/invitations/:token` · `GET /api/write-access/status` · `POST /api/write-access/redeem` · `DELETE /api/write-access/release` · `GET /api/members` · `POST/DELETE /api/members/:code/write` |
| **Health Probes** | `GET /api/health` (liveness, no DB query) · `GET /api/health/ready` (DB & boot integrity check, 503 on failure) |

> Unlock tokens for password-protected pads are accepted exclusively via the `X-Pad-Token` header (comma-separated for multiple pads) or the initial WebSocket `{ type: 'auth', padToken }` frame.

---

## Testing & Benchmarks

```bash
npm run typecheck         # TypeScript check
npm run lint              # ESLint (src/, public JS, worker, scripts + safeClose check)
npm run format:check      # Prettier check
npm test                  # 86 integration tests (node:test, real server subprocesses)
npm run build && npm run test:e2e   # 30 Playwright E2E tests (desktop + mobile breakpoints)
npm run bench             # Same-machine performance benchmark (--quick for fast sampling)
```

---

## Documentation

- [SECURITY.md](SECURITY.md) — Security policy, private vulnerability reporting & defense-in-depth boundaries
- [CONTRIBUTING.md](CONTRIBUTING.md) — Local development workflow, zero-new-runtime-dependency policy & PR checklist
- [CHANGELOG.md](CHANGELOG.md) — Release history, MarkItDown sync verdicts, and benchmark measurements
- [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) — Self-hosted deployment, backup/restore, memory tuning, and troubleshooting
- [docs/batch-2026-12-titles-images-drill.md](docs/batch-2026-12-titles-images-drill.md) — Pad titles, attachment images, and container restore drill
- [docs/performance-and-data-security-2026-12.md](docs/performance-and-data-security-2026-12.md) — Performance baselines, competitive source audit, and security hardening
- [docs/revision-history-and-trash.md](docs/revision-history-and-trash.md) — Revision history & pad trash design spec
- [docs/competitive-analysis.md](docs/competitive-analysis.md) — Open-source landscape comparison & roadmap

## License

[MIT](LICENSE) © 2026 ZMT-ZGX
