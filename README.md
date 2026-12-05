# CoMark-Notepad

> CoMark = **Co**llaborative + **Mark**down

[![CI](https://github.com/ZMT-ZGX/CoMark-Notepad/actions/workflows/ci.yml/badge.svg)](https://github.com/ZMT-ZGX/CoMark-Notepad/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Node](https://img.shields.io/badge/node-%3E%3D20.16-brightgreen)](package.json)
[![Release](https://img.shields.io/github/v/tag/ZMT-ZGX/CoMark-Notepad)](https://github.com/ZMT-ZGX/CoMark-Notepad/tags)

局域网实时协作记事本 + 文件共享 + 文件转 Markdown。一台电脑启动服务，同 WiFi 下的设备打开浏览器即可实时同步文字和文件，无需注册、无需云端。

## 核心特性

- **多 Pad 标签与标题** — 多个独立记事本，支持新建、切换、右键/长按/双击重命名（留空则从正文首行自动推导默认标题；加锁 Pad 解锁前不泄漏标题）
- **Patch 协同算法** — 基于 `diff-match-patch`，多设备同时编辑不丢内容（告别全量覆盖）
- **离线队列** — 断网时编辑进 localStorage（按 pad 隔离），重连后按序自动 flush
- **WS 心跳保活** — 30 秒 ping/pong + 强杀幽灵连接，内存不会泄漏
- **SQLite 全文搜索** — FTS5（trigram 分词）毫秒级搜索（同时检索标题与正文，支持 1–2 字中文短词 LIKE 兜底）；高亮用私有区定界符防 XSS；加锁 Pad 需 unlock token 才出现在结果中
- **文件共享与图片粘贴** — 拖拽 / 粘贴 / 点击上传（Busboy 流式，**100MB** 上限），支持中文文件名；编辑器内粘贴截图直接上传为 Pad 附件并插入引用（断网时小图自动回退内嵌 base64）
- **正文 Markdown 预览** — 一键渲染当前手记（`Ctrl/⌘ + Shift + P`），复用 `marked` + `DOMPurify` 净化与目录提取；附件图片通过带 `X-Pad-Token` 的 `fetch` 加载并释放 Blob URL，加锁手记的图片也能直接预览
- **文件转 Markdown** — PDF / DOCX / XLSX / PPTX / HTML / CSV / TXT / JSON / XML / YAML 及 JPG / PNG / GIF 一键转换（默认 **100MB** 上限，与上传对齐）
- **邀请制访问控制** — 三级权限（公开 / 受邀 / 管理员），HMAC Cookie 认证
- **写权限门控**（公网部署）— `WRITE_ACCESS_MODE=gated` 下访客默认只读，输入口令获 7 天写权限（滑动续期），管理员可授予成员永久写权限（信任白名单，可撤销）。详见[写权限门控](#写权限门控)
- **密码保护** — 单个 Pad 可独立设密；unlock token 只走 `X-Pad-Token` header / WS 首包 auth（不进 URL / access log）
- **修订历史 + 回收站** — 每个 Pad 自动留存快照（可预览、可回滚）；删除是软删，30 天内可从回收站原样恢复。详见 [docs/revision-history-and-trash.md](docs/revision-history-and-trash.md)
- **数据安全兜底** — 启动即做数据库完整性检查（损坏则进入**只读降级**，不再往坏库里写）；备份快照经过完整性校验与附件核对才算成功。详见 [docs/performance-and-data-security-2026-12.md](docs/performance-and-data-security-2026-12.md)
- **深色 / 浅色主题** — 跟随系统 / 手动切换，Apple 设计风格
- **移动端适配** — iOS Safari 兼容，左右滑切 Pad，AlloyFinger 手势
- **二维码快速连接** — 手机扫码即可加入
- **键盘快捷键** — `Ctrl/⌘ + K` 查看完整列表

## 键盘快捷键

| 快捷键 | 功能 |
|--------|------|
| `Ctrl/⌘ + N` | 新建 Pad |
| `Ctrl/⌘ + S` | 强制保存（跳过防抖） |
| `Ctrl/⌘ + E` | 导出当前 Pad 为 Markdown |
| `Ctrl/⌘ + I` | 打开邀请 / 兑换面板 |
| `Ctrl/⌘ + L` | 设置 / 修改 Pad 密码 |
| `Ctrl/⌘ + U` | 打开文件选择器 |
| `Ctrl/⌘ + F` | 搜索文件列表（非编辑区时） |
| `Ctrl/⌘ + Shift + F` | 全文搜索 Pad（SQLite FTS5） |
| `Ctrl/⌘ + Shift + P` | 预览当前 Pad 正文（Markdown 快照） |
| `Ctrl/⌘ + 1-9` | 切换到第 N 个 Pad |
| `Ctrl/⌘ + ,` | 切换主题（auto / dark / light） |
| `Ctrl/⌘ + K` | 显示快捷键帮助 |
| `Esc` | 关闭所有弹窗 |

## 技术栈

| 层 | 选型 |
|---|------|
| 后端 | Node.js 20.16+ · Express 5 · TypeScript |
| 持久化 | better-sqlite3（WAL + busy_timeout）· FTS5 全文搜索 |
| 实时通信 | ws（WebSocket）· diff-match-patch patch 协同 |
| 文件上传 | Busboy multipart 流式 |
| 文件转换 | Worker Thread · mammoth · pdf-parse · read-excel-file · adm-zip · image-size · turndown |
| 认证 | HMAC-SHA256 httpOnly Cookie · 30 天 TTL |
| 运行时校验 | Zod v4 |
| 安全 | Helmet CSP · express-rate-limit · timing-safe 比较 |
| 前端 | 原生 HTML / CSS / ES Modules（零框架）· hotkeys-js · AlloyFinger |
| 测试 | Node.js test runner（155 个集成测试）+ Playwright E2E（28 个）|
| 工程化 | ESLint + Prettier + simple-git-hooks + GitHub Actions CI |

## 快速开始

```bash
git clone <repo-url>
cd collab-notepad
npm install
npm run dev
```

启动后访问：
- 本机：`http://localhost:8000`
- 局域网设备：`http://<本机IP>:8000`（网页端会生成二维码）

### 生产部署

推荐方式：**Docker Compose + Caddy 自动 HTTPS**（应用不直接暴露端口，Caddy 是唯一入口）。

```bash
cp .env.example .env
# 必填：SESSION_SECRET (openssl rand -hex 32) 与 PUBLIC_ORIGIN (https://yourdomain.com)
chmod 600 .env
# 把 Caddyfile 里的 notepad.example.com 换成你的域名
$EDITOR Caddyfile

docker compose up -d --build
docker compose logs -f
```

后续更新与回滚：

```bash
./scripts/deploy.sh --pull     # 备份 → 构建 → 重启 → 等健康检查，失败自动回滚
./scripts/backup.sh            # 单独备份（SQLite 快照 + 上传文件归档）
```

完整流程（备份恢复、资源调优、安全加固、故障排查、非 Docker 的 systemd 部署）
见 **[docs/DEPLOYMENT.md](docs/DEPLOYMENT.md)**。

同类开源项目对比（10 个项目五维横评、差距分析与 P0/P1/P2 改进路线图）
见 **[docs/competitive-analysis.md](docs/competitive-analysis.md)**。

公网团队部署（写权限门控、信任成员白名单、腾讯云清单）
见 **[docs/public-deployment-plan.md](docs/public-deployment-plan.md)**。

修订历史 + Pad 回收站（P0 数据可恢复性改造：快照、回滚、软删恢复、工程实施计划）
见 **[docs/revision-history-and-trash.md](docs/revision-history-and-trash.md)**。

性能与数据安全专项（对标高星项目的调研、实测基线、逐项修复与前后对比）
见 **[docs/performance-and-data-security-2026-12.md](docs/performance-and-data-security-2026-12.md)**。

Pad 标题、图片走附件与容器备份恢复演练（v1.5.0 批设计与验收）
见 **[docs/batch-2026-12-titles-images-drill.md](docs/batch-2026-12-titles-images-drill.md)**。

数据持久化在 `./data` 目录（SQLite 数据库 + 上传文件）；Docker 部署时位于
`notepad-data` 卷中。

## 环境变量

| 变量 | 默认 | 说明 |
|------|------|------|
| `PORT` | `8000` | 服务端口 |
| `SESSION_SECRET` | 随机生成（开发） | HMAC 签名密钥（**生产必填**）。开发模式下若未显式设置，会在 `DATA_DIR/.session_secret`（已被 `.gitignore` 忽略，权限 `0600`）持久化一个稳定密钥，使登录会话在重启后依然有效；生产环境必须用环境变量显式提供 |
| `SESSION_TOKEN_TTL_DAYS` | `30` | Token 有效期（天）|
| `PUBLIC_ORIGIN` | `http://localhost:PORT` | CSRF Origin 校验锚点 |
| `ADMIN_TOKEN` | 无 | 全局管理员令牌 |
| `NODE_ENV` | `development` | 设为 `production` 启用严格模式 |
| `DATA_DIR` | `./data` | 数据目录 |
| `FILE_TTL_HOURS` | `72` | 过期文件回收时限（仅回收未被任何 Pad 正文引用的文件）|
| `MAX_STORAGE_BYTES` | `2GB` | 实例聚合存储上限（配额在 rename 前检查，被拒上传不留盘）|
| `MAX_STORAGE_BYTES_PER_USER` | `512MB` | 按账户存储上限 |
| `FTS_SYNC_DEBOUNCE_MS` | `1200` | 搜索索引（FTS）按 Pad 节流刷新的窗口；正文落盘仍为同步，仅索引可滞后 |
| `TRASH_TTL_DAYS` | `30` | 回收站保留天数；超期 Pad 由小时级清理任务彻底清除（正文、附件、历史快照）|
| `REVISION_SNAPSHOT_INTERVAL_MS` | `300000` | 修订快照最小时间间隔（5 min）|
| `REVISION_MAX_VERSION_GAP` | `50` | 触发快照的版本差阈值（时间或版本差任一满足即落盘）|
| `MAX_REVISIONS_PER_PAD` | `50` | 每 Pad 快照上限（首版锚点永不淘汰）|
| `WRITE_ACCESS_MODE` | `open` | `gated` = 访客只读，需写权限才可编辑（公网部署建议）|
| `WRITE_PASSPHRASES` | 无 | 逗号分隔的写权限口令，格式 `<phrase>[:<days>]`（省略天数用 `WRITE_GRANT_TTL_DAYS`）|
| `WRITE_GRANT_TTL_DAYS` | `7` | 口令兑换的写权限有效期（滑动续期）|
| `WS_ALLOW_NO_ORIGIN` | `false` | `true` 时放行不带 Origin 头的 WS 客户端（非浏览器脚本）；默认 fail-closed |
| `CONVERT_MAX_BYTES` | `104857600` | 转 Markdown 的文件大小上限（100MB）；同时作为归档解压总上限 |
| `CONVERT_TIMEOUT_MS` | `60000` | 转换超时（ms）|

## 协同模型

```
                client A                server                client B
                   │                      │                      │
   typing ──── patch_make ────► WS {patch}                       │
                   │             applyPatch ─┐                   │
                   │                  updatePadText             │
                   │                  broadcast {patch} ────────►│
                   │             ◄── patch-ack                  │
                   │                      │           patch_apply │
                   │                      │                update│
```

- **客户端**只发 diff patch（不传全文），带宽极省
- **服务端**串行应用 patch（baseVersion 不符直接 nack），广播帧**仅含 diff**——接收方对本地 shadow `patch_apply` 重建正文，失败自动走 HTTP 重同步；ack 同样只回版本号，一次击键不再序列化两份全文档
- **接收方**用 `dmp.patch_apply` 合并，**光标位置不跳动**
- **正文落盘同步**（崩溃不丢字），但 FTS trigram 搜索索引按 Pad **节流刷新**（默认 1.2s），启动时全量对账
- **在线成员**（presence）：头部彩色芯片显示谁在房间里、谁正在输入；服务端只转发，不做存储
- **断网时**patch 暂存 `localStorage`（key 按 padId 隔离），`onopen` 时按序发送

> ⚠️ 当前实现**没有 OT/CRDT**：两人在同一位置同时插入时，后到的 patch 可能失败，需要重新同步基线。Google Docs 级别的无冲突编辑需要引入 Yjs / Automerge。

## 访问控制模型

```
公开 Pad（ownerUserId=null）    →  任何已认证用户
私人 Pad（ownerUserId=X）       →  用户X + 被X邀请的用户
全局管理员（ADMIN_TOKEN）     →  所有区域的完全访问权
```

> **新建 Pad 默认是私有的**（归属创建者）。仅老版本的 Pad #1 是公开的（`owner_user_id=NULL`）；
> 全新部署以零 Pad 启动，不再播种公开 Pad #1——因为公网部署下它对任何注册者可见。
> 旧库若仍有一个公开 Pad #1，建议在「成员管理」中删除或将其内容迁移到私人 Pad。

| 操作 | 公开 Pad | 私人 Pad | Admin |
|------|----------|----------|-------|
| 读取 / 编辑 | ✓ 所有认证用户 | ✓ 所有者+受邀 | ✓ |
| 上传 / 删除文件 | ✓ 任何已认证用户 ¹ | ✓ 所有者+受邀 | ✓ |
| 设置密码 / 删除 Pad | 仅 Admin | ✓ 所有者 | ✓ |

> **¹ 公开 Pad 的文件删除（有意为之）**：公开 Pad（`ownerUserId` 与 `creatorCode` 均为空）上，**任何已登录用户都可以删除 / 清空文件，不要求必须是上传者本人**。此设计针对「单人在本机使用」的场景——本应用的身份由浏览器自动注册，每次服务重启会使旧会话失效并产生一个全新身份，若严格按 owner 校验，用户将无法删除自己之前上传、但挂在旧身份下的文件。权衡如下：
> - **匿名用户**删除任何文件仍被拒绝（`DELETE /api/files/:id` 返回 401，批量清空返回 403）。
> - **私人 Pad**（有 `ownerUserId`）的删除 / 清空权限完全不变，仍仅限所有者、受邀者与管理员。
> - **多人 / 共享部署注意**：若把本服务部署给多人共用，公开 Pad 上任意登录用户可删他人文件。如需严格权限，请设置 `ADMIN_TOKEN`（见下「环境变量」）并在共享前评估此行为；当前版本默认保留此放宽以保障单人本地体验。

## API

### 认证
- `POST /api/auth/register` — 自动注册
- `POST /api/auth/verify` — 验证 Token
- `GET  /api/auth/me` — 当前用户信息
- `POST /api/auth/logout` — 撤销当前会话

### 邀请
- `POST   /api/invitations` — 生成邀请令牌
- `POST   /api/invitations/redeem` — 兑换邀请
- `DELETE /api/invitations/:token` — 删除令牌

### Pad
- `GET  /api/state` — 获取可访问的 Pads + 文件（含 `title` / `explicitTitle`；加锁 Pad 未解锁时隐藏标题与文件列表）
- `GET  /api/search?q=<terms>` — FTS5 全文搜索（**先按可见范围过滤、再截断 20 条** —— 自己的 Pad 不会被他人的结果挤掉；加锁 Pad 需 `X-Pad-Token`，支持逗号分隔多 token）。同时命中显式标题与正文（标题权重更高）；≥3 字符词为子串匹配（trigram），1–2 字符词（常见中文双字词）走 LIKE 兜底；纯数字查询命中 Pad id 时首位直达（`kind: "pad-id"`）
- `POST /api/pads` — 创建 Pad
- `PATCH /api/pads/:id` — 设置或清空 Pad 显式标题 `{ title: string | null }`（仅管理者；受写权限门控）
- `PUT  /api/pads/:id/text` — 全量更新文本（HTTP 兜底；加锁需 header）
- `POST /api/pads/:id/text` — 同上，供 `sendBeacon` / unload 兜底
- `GET  /api/pads/:id/revisions` — 修订快照元数据列表（仅管理者；不含正文）
- `GET  /api/pads/:id/revisions/:rid` — 单条快照全文预览（仅管理者）
- `POST /api/pads/:id/revisions/:rid/restore` — 回滚到指定快照（必传 `baseVersion`；回滚前当前状态自动留存为快照）
- `DELETE /api/pads/:id` — 移到回收站（软删除，30 天内可恢复）
- `POST /api/pads/:id/password` — 设置 / 修改 / 清除密码
- `POST /api/pads/:id/unlock` — 校验密码，返回 unlock token

### 回收站
- `GET    /api/trash` — 当前用户可管理的已删 Pad 列表（含 `deletedAt` / `expiresAt` / `title`；加锁 Pad 隐藏 `title`）
- `POST   /api/trash/:id/restore` — 从回收站恢复（正文、版本、附件引用、密码全部原样保留）
- `DELETE /api/trash/:id` — 彻底删除（物理清除正文、附件、历史快照，不可恢复）

### 文件
- `POST   /api/upload` — multipart 上传（加锁 Pad 需 `X-Pad-Token` header，不接受 query）
- `GET    /api/files/:id` — 下载（加锁需 `X-Pad-Token` header）
- `DELETE /api/files/:id` — 删除
- `GET    /api/convert/capabilities` — 获取可转换格式与 `maxBytes`（默认 100MB）
- `POST   /api/convert/:fileId` — 将已上传文件转为 Markdown（默认 ≤100MB）

> **Unlock token**：所有需要解锁的 HTTP 路径只认请求头 `X-Pad-Token`（可逗号分隔多个）。**不要**使用 `?padToken=`——会进 access / proxy 日志。

### 写权限门控

公网部署设 `WRITE_ACCESS_MODE=gated` 后，访客默认只读，需持写权限才可编辑。

- `GET    /api/write-access/status` — 当前用户写权限状态
- `POST   /api/write-access/redeem` — 用口令兑换写权限（`{ passphrase }`，7 天滑动续期）
- `DELETE /api/write-access/release` — 主动释放自己的写权限
- `GET    /api/members` — 成员列表（`X-Admin-Token`）
- `POST   /api/members/:code/write` — 授予成员永久写权限（`X-Admin-Token`）
- `DELETE /api/members/:code/write` — 撤销成员写权限（`X-Admin-Token`）
- `PATCH  /api/auth/me` — 设置昵称 `{ displayName }`

> **信任成员白名单** 替代「永久后门口令」：管理员把指定成员标记为信任，该成员永久可写、无需口令，可按人撤销、可审计，无共享密钥泄露风险。
> WebSocket 写路径每次 patch 复检写权限，失效发 `{ type:'write-denied' }` 并以关闭码 **4405** 关闭连接（与 4403 Pad 锁定、4001 速率超限风格一致）。

### 健康探针

- `GET /api/health` — **存活探针**，只看进程是否活着，不碰数据库（Docker 健康检查用它）
- `GET /api/health/ready` — **就绪探针**，查询数据库并返回 `pads` / `files` 数量；数据库不可达，**或启动时的完整性检查未通过**时返回 503

> 数据库损坏时实例不会带着坏库继续读写，而是进入**只读降级**：读请求照常，`/api` 下的写请求返回 503 `{ code: 'DB_INTEGRITY' }`，WS 补丁以关闭码 **1013** 拒绝且不应用。此时应从最近一份**校验通过**的备份恢复（`docs/DEPLOYMENT.md` §5 / §9）。

### WebSocket
连接：`ws://host:port/?pad=<padId>`（session token 通过 Cookie 自动携带；锁定的 pad 需要连接后第一时间发 `{ type: 'auth', padToken }` 消息）

**客户端 → 服务端**
- `{ type: 'auth', padToken }` — 加锁 Pad 建连后首包鉴权
- `{ type: 'patch', padId, data, seq?, operationId?, baseVersion? }` — 发送 diff patch（服务端每次写会复检 unlock token 与写权限）

**服务端 → 客户端**
- `{ type: 'hello', wsId, padId, userId }` — 连接建立（含 unlock 鉴权成功）
- `{ type: 'patch', padId, data, textVersion, senderId }` — 远端 patch 广播（**仅 diff**；接收方对 shadow `patch_apply` 重建正文，失败时走 HTTP 重同步）
- `{ type: 'patch-ack', textVersion, seq }` — 单个 patch 已成功应用（**不回传正文**：baseVersion 匹配意味着服务端正文与发送方已持有文本一致）
- `{ type: 'patch-nack', padId, text, textVersion }` — 应用失败（含 baseVersion 不匹配），回传权威正文（仅发送者）
- `{ type: 'text-update', padId, text, textVersion }` — 全量文本快照
- `{ type: 'presence', padId, wsId, name?, active?, gone? }` — 在线成员/编辑状态转发（服务端只转发不存储）
- `{ type: 'presence-request', padId }` — 有新连接加入，请各客户端广播一次自己的 presence
- `{ type: 'online-count', padId, count }` — 在线人数
- `{ type: 'file-added' | 'file-deleted', padId, ... }` — 文件事件
- `{ type: 'pad-created' | 'pad-updated' | 'pad-deleted', ... }` — Pad 事件
- `{ type: 'write-denied', padId, reason }` — 写权限缺失/过期（仅 gated 模式）
- 关闭码 **4403** — Pad 锁定 / unlock token 失效；**4404** — Pad 不存在或已被移入回收站；**4001** — patch 速率超限；**4405** — 写权限缺失/过期（gated 模式）；**1013** — 连接数达到上限、服务过载，或数据库完整性检查失败（实例只读降级，补丁不会被应用）

## 测试

```bash
npm test                  # 全部集成测试（155 个）
npm run typecheck         # TypeScript 严格检查
npm run lint              # ESLint
npm run format:check      # Prettier
npm run test:e2e          # Playwright E2E，28 个（需先 npm run build）
npm run bench             # 性能基准：只用于同机前后对比，不是测试、不进 CI
```

## 项目结构

```
collab-notepad/
├── src/
│   ├── server.ts          # 启动入口（DI 组装、HTTP/WS、优雅关闭）
│   ├── app.ts             # Express 应用（中间件、/api/search）
│   ├── config.ts          # 环境变量 + 常量
│   ├── types.ts           # 核心类型 + WsMessage union
│   ├── auth/              # session.ts · password.ts
│   ├── middlewares/        # auth.ts · security.ts · writeAccess.ts · errorHandler.ts
│   ├── routes/            # auth · pads · trash · files · invitations · convert · health · writeAccess（含 members）
│   ├── services/          # padService · fileService · inviteService · convertService · versionService · writeAccessService
│   ├── db/                # sqlite.ts (含 FTS5 schema + 触发器) · pads · files · revisions · users · invitations · writeGrants · migrate
│   ├── store/             # DataStore facade
│   ├── validators/        # Zod schemas
│   ├── utils/             # crypto · auth · errors · file · logger · padTitle · clientIp（反代后的客户端 IP，WS 限流用）
│   └── ws/                # connections · broadcast · index · handlers · validate · close
├── public/
│   ├── index.html
│   ├── js/                # ES Modules（零框架）
│   │   ├── core.js        # state singleton（形状 + setter 都在这里）
│   │   ├── text-sync.js   # patch 同步、离线队列、图片粘贴上传（断网小图回退）
│   │   ├── ws.js          # WS 客户端
│   │   ├── server.js      # HTTP API 客户端
│   │   ├── pads.js        # Pad 标签（含右键/长按菜单：重命名 / 历史版本 / 移到回收站）
│   │   ├── history.js     # 修订历史 / 回收站 UI
│   │   ├── router.js      # hash 路由（#/pad/<id> 直达 + 前进后退）
│   │   ├── files.js       # 文件列表
│   │   ├── search.js      # FTS5 搜索 UI
│   │   ├── preview.js     # Markdown 预览（文件 + 正文快照，带 X-Pad-Token 图片加载）+ TOC
│   │   ├── presence.js    # 在线成员芯片（纯转发）
│   │   ├── write-access.js# 写权限 UI：只读横幅 / 可写 chip / 口令弹窗 / 成员管理
│   │   ├── shortcuts.js   # 键盘快捷键
│   │   ├── invitation.js  # 邀请/兑换
│   │   ├── modals.js      # 弹窗
│   │   ├── export.js      # 导出 + beforeunload
│   │   ├── theme.js       # 主题切换
│   │   ├── qr.js          # 二维码
│   │   └── gestures.js    # 移动端手势
│   ├── vendor/
│   │   └── diff_match_patch.js   # 浏览器全局（从 node_modules 包装）
│   └── style.css
├── convert-worker.js      # Worker Thread 文件转换引擎
├── bench/                 # 性能基准 run.js（npm run bench）
├── tests/                 # 集成测试（155 个，共享 harness 在 tests/helpers.js）
│   ├── identity.test.js
│   ├── smoke.test.js
│   ├── revision.test.js   # 修订历史（快照节流/淘汰/预览/回滚）
│   ├── trash.test.js      # 回收站（软删零泄露/恢复完整性/TTL 清理）
│   ├── convert.test.js
│   ├── write-access.test.js
│   ├── security.test.js
│   ├── concurrency.test.js
│   ├── integrity.test.js  # 备份校验（含容器内暂存位置）+ 启动完整性检查/只读降级
│   └── e2e/               # Playwright E2E（28 个）
├── scripts/               # 运维：deploy.sh（构建+健康检查+回滚）· backup.sh（校验过的快照）· restore.sh · backup-drill.sh（隔离容器演练）· sqlite-backup.js
├── docs/                  # DEPLOYMENT.md（自托管运维手册）· batch-2026-12-titles-images-drill.md · performance-and-data-security-2026-12.md · revision-history-and-trash.md · competitive-analysis*.md
├── Dockerfile             # 多阶段生产镜像
├── docker-compose.yml     # Compose + Caddy；服务级 mem_limit / cpus
├── Caddyfile              # 反向代理 + 自动 HTTPS
├── .env.example
└── data/                  # 运行时自动生成
```

## 已知限制

- **冲突合并** — 两人在同一位置同时插入时后到 patch 可能失败（无 OT/CRDT）
- **没 OT/CRDT** — 重度并发编辑建议升级到 Yjs

## Changelog

### v1.1.0 (2026-07-05)

**Patch 协同 + 全文搜索 + 离线队列**

- **Patch 协同算法** — 引入 `diff-match-patch`，前端用 `lastSyncedText` 维护基准，WS 只发 patch；服务端 `padService.applyPatch` 应用后广播 patch；接收方用 `patch_apply` 合并，光标位置尽力保留
- **离线队列** — `localStorage` 按 pad 隔离（`patch-queue:${padId}`），断网编辑暂存；认证完成的 `hello` 后按序 flush；`beforeunload` 捕捉未同步尾巴（有 token 用 keepalive fetch，无 token 用 sendBeacon）
- **WS 心跳保活** — 已有 30s ping/pong 机制；客户端重连时先发 `{ type: 'auth', padToken }`（不再走 URL，避免日志泄露）；写路径每次复检 unlock token
- **SQLite FTS5 全文搜索** — `pad_search` 虚拟表（trigram 分词）+ AI/AD/AU 触发器自动同步；`/api/search?q=...` 按 bm25 排序；访问范围 + 加锁门禁；snippet 用 `U+E000/E001` 定界防 XSS
- **WAL + busy_timeout=5000** — 消除 99% SQLITE_BUSY 报错
- **离线横幅 UI** — `<div id="offline-banner">` 黄色固定顶栏
- **Markdown TOC** — preview 渲染后提取 h1-h3 生成悬浮目录，点击平滑滚动
- **Ctrl/⌘ + Shift + F 全文搜索** — header 搜索按钮 + 下拉结果
- **图片粘贴 → base64** — 编辑器 `paste` 拦截，>2MB 拒绝，存为 `![](data:...)` 插入文本
- **本地 vendor** — `diff-match-patch` 复制到 `public/vendor/`，避免外网依赖 + CSP 冲突
- **类型化** — `WsPatch` 加入 `WsMessage` union；`padService` 加 `applyPatch` 方法
- **代码审查修复** — 修复 5 项 Critical（broken imports / CSP / 访问控制 / pad 隔离 / patch_apply 校验）+ 4 项 Warning（CDN 404、searchSnippet 假 FTS5、searchSnippet 列索引、缺离线持久化）

### v1.1.1 (2026-07-07)

**代码审查加固（10 项）**

- **`padId` 兜底修正** — 删除/清理文件过滤改严格相等；默认查找 `|| 1` → `?? 1`
- **`DiffMatchPatch` 单例** — 前后端分别提升为 `padService` 类字段与 `getDmp()` 模块单例，减少 GC 压力
- **发送端影子时序** — `text-sync.js` 在 `ws.send()` 之后才更新 `lastSyncedText`，避免断连分叉
- **搜索高亮修复** — 服务端 `<mark>` 片段按 HTML 渲染，否则转义文本（修复失效且无 XSS）
- **WebSocket `maxPayload`** — 设置 2MB 上限，防超大帧耗尽内存
- **CSP 收紧** — `scriptSrc` 移除未使用的 `cdn.jsdelivr.net`
- **`/api/auth/verify` 补 `checkOrigin`** — 与 `/register` / `/logout` 一致
- **邀请 `maxUses` 原子强制** — 事务内「先条件递增再插授权」，超限额回滚并避免 orphan 授权
- **测试 72/72 全通过**（较 1.1.0 新增 4 个用例）

> 注：审查报告的首项「`::root` 拼写错误」经核验为误报，样式本就正常。

### v1.1.2 (2026-07-08)

**公开 Pad 文件删除权限放宽（有意为之）**

- 公开 Pad 上任意已登录用户可删除 / 清空文件，忽略 owner；匿名删除仍被拒；私人 Pad 权限不变
- 背景与多人部署的安全权衡见上方「访问控制模型」¹ 注释
- 其他修复：**上传大文件永久卡死**（`req.destroyed` 误判中断，改用 `!req.complete`）、**PDF 转 Markdown 全部失败**（pdf-parse v2 `PDFParse` 类迁移）、IPv6 私网识别补全、`SESSION_SECRET` 开发期持久化（`0600`）、`isPublicPad` 去重、粘贴上传文件/截图、hotkeys-js 容错、限流范围收窄、CSP 重新允许 cdn.jsdelivr.net（SRI）

### v1.1.3 (2026-07-12)

**安全加固（Pad unlock / 搜索 / 转换）**

- **搜索 XSS** — FTS snippet 改用 `U+E000/E001` 定界，客户端 escape 后再还原 `<mark>`
- **Unlock token 仅 header** — 下载/上传/搜索/state/改密不再接受 `?padToken=`；多 token 逗号分隔
- **加锁门禁** — 搜索与 state 文件列表对未解锁 Pad 隐藏内容；解锁后自动 `refreshPads`
- **WS 写复检锁** — 每次 patch 校验 `ws.unlockToken`，失效 `4403`
- **转换上限 100MB** — `CONVERT_MAX_BYTES` 默认与上传对齐
- **安全审计（2026-09-03）** — 见 `CHANGELOG.md [1.2.3] › 安全专项修复（S1–S8）`：`npm audit` 0 漏洞；WS 原型污染 / close-reason 崩溃修复、上传孤儿文件与 zip 炸弹防护、嵌套 worker 回收、预览 XSS + DOMPurify 版本固定、加锁 Pad 离线队列改为仅存内存、不落 `localStorage`、跨用户文件删除权限复检。回归测试 `tests/security.test.js`

### v1.2.0 (2026-09-01)

**自托管部署优化 + 协作手感与开销修复**

- **自托管部署方案** — Docker Compose + **Caddy 自动 HTTPS**（应用不直接暴露端口，Caddy 为唯一入口）；配套 `scripts/deploy.sh`（失败自动回滚）、`scripts/backup.sh`（SQLite 一致性快照）与运维手册 `docs/DEPLOYMENT.md`
- **资源限制此前形同虚设** — `deploy.resources.limits` 仅在 Swarm / `--compatibility` 生效，标准 `docker compose up` **完全不应用**；改用服务级 `mem_limit` / `cpus`
- **转换内存不再 OOM** — 转换并发与 worker 堆由硬编码改为可配（`CONVERT_MAX_CONCURRENT` / `CONVERT_WORKER_HEAP_MB`），原 3×512MB = 1.5GB 峰值远超容器上限
- **启动配置自检** — 新增生产环境误配告警（http 源导致 Secure Cookie 失效、`TRUST_PROXY_HOPS=0` 导致限流共用桶、`SESSION_SECRET` 过短等）；并修复原 `PUBLIC_ORIGIN` 告警因默认值兜底而**恒不触发**的问题
- **协作手感** — 新增 `mapCaret()` 光标映射，远端编辑不再把光标弹到文末；IME 组合态期间不写入编辑器，中文输入不再被远端编辑打断
- **开销优化** — 每次编辑的广播从两份全文档降为一份；元数据查询不再读取正文；健康检查改用 `COUNT(*)`（原每 30 秒全量加载所有 Pad 正文）
- **日志增强** — 访问日志补状态码与耗时；`cookie` / `authorization` / `x-pad-token` 等敏感头自动脱敏

> ⚠️ **契约变更**：`/api/health` 的 `pads` / `files` 字段移至新增的 `/api/health/ready`。存活探针不再查库（避免繁忙的 SQLite checkpoint 导致容器被误重启），就绪探针查库并在数据库不可用时返回 503。外部监控若读取这两个字段需改指就绪端点。

### v1.2.3 (2026-09-05)

**安全专项修复 + 同步协议瘦身 + 写权限门控落地**

- **写权限门控（`WRITE_ACCESS_MODE=gated`）** — 公网部署下访客默认只读：口令兑换（7 天滑动续期）/ 信任成员白名单 / 管理员四层模型，覆盖全部 12 条写路径（11 HTTP + WS patch，失效 4405 关闭）
- **并发控制改为强制** — 每条 patch / 整篇写入必须携带 `baseVersion`，缺失即拒绝（WS `patch-nack` / HTTP 409），不再可能靠省略字段静默覆盖并发编辑；WS 握手 fail-closed（无 Origin 需显式 `WS_ALLOW_NO_ORIGIN=true`）
- **同步协议瘦身** — `patch-ack` 只回版本号、广播帧只含 diff（接收方按 shadow 重建），每击键带宽与序列化 CPU 大幅下降；FTS 索引从每击键全量重建改为每 Pad 节流（`FTS_SYNC_DEBOUNCE_MS`）
- **安全专项（S1–S8）** — WS 原型链污染 / close-reason 崩溃、zip 炸弹两层防护、预览 XSS + DOMPurify 固定、加锁 Pad 离线队列仅存内存、跨用户删除复检；聚合存储配额（`MAX_STORAGE_BYTES` / `MAX_STORAGE_BYTES_PER_USER`）；`npm audit` 0 漏洞
- **文件生命周期** — TTL 只回收未被正文引用的附件；上传 `.part` + `rename` 原子落盘
- **在线成员 presence** — 头部彩色芯片（relay-only，服务端零存储）；昵称（`PATCH /api/auth/me`）+ 成员管理 API
- **转换器对齐 markitdown v0.1.8b1** — CSV BOM 剥离与空白行语义同步

完整历史见 [CHANGELOG.md](CHANGELOG.md)。

## License

[MIT](LICENSE) © 2026 ZMT-ZGX

自托管、修改、商用均自由，唯须在软件副本中保留上述版权与许可声明。
