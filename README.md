# CoMark-Notepad

> **Co**llaborative + **Mark**down — 轻量自托管的局域网实时协作记事本、文件共享与文档转 Markdown 工具

**简体中文** | [English](README.en.md)

[![CI](https://github.com/ZMT-ZGX/CoMark-Notepad/actions/workflows/ci.yml/badge.svg)](https://github.com/ZMT-ZGX/CoMark-Notepad/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)
[![Node](https://img.shields.io/badge/node-%3E%3D22.3-brightgreen)](package.json)
[![Release](https://img.shields.io/github/v/tag/ZMT-ZGX/CoMark-Notepad)](https://github.com/ZMT-ZGX/CoMark-Notepad/tags)

打开浏览器即可开始写作，无需注册账号、不依赖云服务、前端零框架构建。适合家庭/工作室局域网、研读小组与个人/小团队私有云部署。

---

## 为什么做 CoMark？

市面上的自托管文档工具大多要么重（Outline / Docmost / AFFiNE 需要 PostgreSQL、Redis 与重型富文本栈），要么只做纯文本（Rustpad 缺少文件共享、权限与持久化历史）。**CoMark 取一个极简但完整的工程平衡点：**

- **单进程 + 单库**：Node.js 22.3+ 与 SQLite（WAL + FTS5）直接运行，开发只需 `npm run dev`，生产一套 Docker Compose + Caddy 自动 HTTPS。
- **离线优先 + 极简 PWA**：全部前端库自托管在 `public/vendor/`；内置原生 Service Worker App Shell 与未加锁手记离线快照降级（严格不缓存 `/api/*` 与加锁内容），断网输入按 Pad 隔离暂存 `localStorage`，重连后自动按序同步。
- **开箱即用的文档转换**：上传的 PDF / DOCX / XLSX / PPTX / HTML / CSV / 图片等附件可在独立 Worker 线程内一键转为 Markdown，无需外接 Python 或商业 API。

---

## 界面预览

| 桌面分栏实时预览与工具栏 | 目录分组、标签筛选与反向链接 |
| :---: | :---: |
| ![桌面分栏预览](docs/screenshots/desktop-split.png) | ![组织抽屉与反向链接](docs/screenshots/desktop-organizer.png) |

<details>
<summary>移动端适配预览（390px 断点）</summary>

<p align="center">
  <img src="docs/screenshots/mobile-editor.png" alt="移动端编辑界面" width="360" />
</p>

</details>

---

## 核心特性

### 实时协作、高并发合并与信息组织
- **多 Pad 标签、置顶与目录抽屉** — 支持新建、切换、置顶（★ 优先排序）、文件夹分组与最多 8 个标签；通过组织抽屉（`Ctrl/⌘ + Shift + O`）按置顶、文件夹、标签芯片及 `[[wiki links]]` 反向链接快速组织知识网络，可通过 `MAX_PADS` 配置实例手记上限（默认 50，最高 500）。加锁 Pad 在解锁前严格隐藏标题、分组、标签、置顶与文件列表。
- **不相交区间 OT 合并与协同光标行号** — 基于 `diff-match-patch` 的增量补丁同步与服务端不相交片段 OT Rebase（无重叠编辑自动合并免冲突，重叠/相邻区仍严格 NACK 保护，NACK 触发 30–120ms 随机抖动重试）；在线协作者芯片实时附带 `L<行号>` 徽标并支持点击滚动跳转。
- **编辑器工具栏、智能键位与分栏实时预览** — 顶置紧凑 Markdown 工具栏（基于 `execCommand` 完整保留原生撤销栈），支持 `Tab`/`Shift+Tab` 缩进、列表与任务清单智能回车续行、选中符号自动包裹、`Alt+↑/↓` 移动行及 `[[` 双链自动补全；桌面端（≥900px）支持一键切换左右分栏实时预览（`Ctrl/⌘ + Shift + V`）并双向滚动同步。
- **在线状态、离线 PWA 与 Hash 路由** — 内置零依赖 Web App Manifest 与 Network-First Service Worker（严格跳过 `/api/*`，未加锁手记离线可看可改）；支持 `#/pad/<id>` 与 `#/trash` 深链接。

### 全文搜索与 Markdown 预览
- **SQLite FTS5 双路径检索** — 3 字符及以上走 trigram `MATCH`，1–2 字符中文短词走 `LIKE` 兜底，纯数字直达 Pad，并支持 `tag:` / `folder:` 前缀筛选；同时检索标题与正文（`bm25` 权重向标题倾斜），先做权限与解锁过滤再截断结果，高亮定界符使用私有区字符防 XSS。
- **正文快照、双向链接与附件预览** — 一键预览当前 Pad 正文（`Ctrl/⌘ + Shift + P`）或已上传 `.md` 文件，使用 `marked` + `DOMPurify` 净化渲染并生成悬浮目录（TOC），`[[#id]]` / `[[标题]]` 自动解析为可点击双链；编辑器粘贴图片优先上传为 Pad 附件（断网时小图回退内嵌 `data:` URL），预览通过带 `X-Pad-Token` 请求头的 `fetch` 转 `blob:` URL 加载。

### 文件共享与文档转 Markdown
- **流式上传与引用保护** — 拖拽、粘贴或点击上传（Busboy 流式，单文件上限 **100 MB**），支持中文文件名，内置实例与单用户存储配额；被 Pad 正文引用的附件在 TTL 过期清理时自动保留。
- **Worker 线程文档转换** — 支持 **PDF / DOCX / XLSX / PPTX / HTML / CSV / TXT / LOG / JSON / XML / YAML** 与 **JPG / PNG / GIF**（EXIF/尺寸提取），转换语义对标 [microsoft/markitdown](https://github.com/microsoft/markitdown)（已同步至 `v0.1.10`）；按格式懒加载依赖、支持独立 `ArrayBuffer` 零拷贝移交与两层防 ZIP 炸弹校验。

### 安全、可恢复性与自托管运维
- **三级访问控制 + 写权限门控** — 支持公开、私人（所有者 + 邀请链接）与全局管理员；公网部署可开启 `WRITE_ACCESS_MODE=gated` 访客默认只读，通过口令兑换（7 天滑动续期）或管理员信任白名单授予写权限（覆盖全部 14 条 HTTP 写路径 + WS 写复检；撤回自己发出的邀请始终可用）。
- **单 Pad 密码保护** — 解锁令牌只走 `X-Pad-Token` 请求头与 WS 首包 `auth`（不进 URL 与访问日志），生产日志自动脱敏敏感头与凭证。
- **修订历史与回收站** — 自动按时间/版本差节流留存快照（首版锚点永不淘汰），支持单条预览与带版本冲突保护的回滚；删除 Pad 为软删除，30 天内可从回收站完整恢复正文、版本历史、附件引用与密码设置。
- **数据库完整性兜底与容器演练** — 启动执行 `PRAGMA quick_check`，异常自动进入只读降级；提供 `deploy.sh`（自动回滚）、`backup.sh`（快照完整性 + 附件核对）、`restore.sh`（临时容器原子替换 + WAL 清理）与 `backup-drill.sh`（CI 每次推送均执行真实容器恢复演练）。

---

## 快速开始

### 本地开发（无需 Docker）

```bash
git clone https://github.com/ZMT-ZGX/CoMark-Notepad.git
cd CoMark-Notepad
npm install
npm run dev
```

启动后访问 `http://localhost:8000`（同一局域网设备可直接扫码或访问终端打印的局域网地址）。

### 生产部署（推荐：Docker Compose + Caddy 自动 HTTPS）

```bash
cp .env.example .env
# 必填：SESSION_SECRET (openssl rand -hex 32) 与 PUBLIC_ORIGIN (https://yourdomain.com)
chmod 600 .env
# 将 Caddyfile 中的域名替换为你的域名
$EDITOR Caddyfile

docker compose up -d --build
docker compose logs -f
```

日常运维与演练脚本：

```bash
./scripts/deploy.sh --pull     # 备份 → 构建 → 重启 → 就绪探针检查（失败自动回滚）
./scripts/backup.sh            # 一致性 SQLite 快照 + 附件归档 + 完整性校验
./scripts/restore.sh <stamp>   # 停机 → 临时容器校验与原子恢复 → 清理 WAL → 重启
./scripts/backup-drill.sh      # 在隔离 Compose 容器中一键跑通备份恢复全链路演练
```

完整运维手册（资源预算调优、安全加固清单、故障排查与 systemd 非容器部署）见 **[docs/DEPLOYMENT.md](docs/DEPLOYMENT.md)**。

---

## 协同与架构概览

```text
               Client A                  Server (Express + ws)               Client B
                  │                                │                              │
  typing ─── patch_make ───► WS {patch, baseVer}   │                              │
                  │                       applyPatch (SQLite WAL)                 │
                  │                                ├─── broadcast {patch} ───────►│
                  │         ◄── patch-ack {ver} ───┘                  patch_apply │
                  │                                                 mapCaret() ───▼
```

- **存储、协同与索引**：`pads` 正文与目录属性（`folder` / `tags` / `pinned`）同步落盘（保障崩溃不丢字）；WS 并发写入对不相交区执行服务端 OT Rebase（重叠区保留 `patch-nack` + 30–120ms 抖动重试），`presence` 透传实时 `L<line>` 行号；`pad_search`（FTS5 trigram）与 `pad_file_refs` 按 Pad 节流刷新（默认 `1200ms`），启动与关停自动对账/排空。
- **技术栈**：Node.js 22.3+ · TypeScript · Express 5 · `better-sqlite3` · `ws` · `diff-match-patch` · Busboy · Helmet · 零依赖内置校验器 · 原生 HTML/CSS/ES Modules + 极简 PWA。

### 访问控制模型

| 动作 | 公开 Pad (`ownerUserId=null`) | 私人 Pad (`ownerUserId=X`) | 管理员 (`X-Admin-Token`) |
|---|---|---|---|
| 读取 / 编辑 | 所有已认证用户 | 所有者 + 受邀成员 | 全部 |
| 上传 / 删除文件 | 所有已登录用户 | 所有者 + 受邀成员 | 全部 |
| 重命名 / 分组标签置顶 / 设密 / 回滚 / 删移回收站 | 仅创建者 / 管理员 | 所有者 | 全部 |

> **写权限门控（`WRITE_ACCESS_MODE=gated`）**：启用后访客默认只读，需通过 `POST /api/write-access/redeem` 兑换口令或由管理员授予永久写权限，门控覆盖全部 **14 条 HTTP 写路径**及 WebSocket `patch` 帧（撤回邀请保留豁免）。

---

## 键盘快捷键

| 快捷键 | 功能 | 快捷键 | 功能 |
|---|---|---|---|
| `Ctrl/⌘ + N` | 新建 Pad | `Ctrl/⌘ + F` | 搜索文件列表（非编辑区） |
| `Ctrl/⌘ + S` | 强制立即保存 | `Ctrl/⌘ + Shift + F` | 全文搜索 Pad（FTS5 + `tag:`/`folder:`） |
| `Ctrl/⌘ + E` | 导出为 Markdown | `Ctrl/⌘ + Shift + P` | 预览当前 Pad 正文 |
| `Ctrl/⌘ + Shift + O` | 目录与标签抽屉 | `Ctrl/⌘ + Shift + V` | 切换桌面端分栏实时预览 |
| `Ctrl/⌘ + B` | 粗体包裹/取消（编辑器内） | `Ctrl/⌘ + /` | 切换任务勾选 / 列表前缀 |
| `Ctrl/⌘ + Shift + D` | 复制当前行/选中行 | `Alt + ↑ / ↓` | 上下移动当前行/选中行 |
| `Tab / Shift + Tab` | 缩进 / 反缩进 | `Ctrl/⌘ + 1-9` | 切换到第 N 个 Pad |
| `Ctrl/⌘ + I` | 打开邀请 / 兑换面板 | `Ctrl/⌘ + L` | 设置 / 修改 Pad 口令 |
| `Ctrl/⌘ + U` | 上传文件 | `Ctrl/⌘ + ,` | 切换主题（auto/dark/light） |
| `Ctrl/⌘ + K` | 快捷键帮助 | `Esc` | 关闭补全 / 抽屉 / 弹窗 |

---

## 常用环境变量

完整说明与全部可调参数见 [.env.example](.env.example)。

| 变量 | 默认值 | 说明 |
|---|---|---|
| `PORT` | `8000` | 服务监听端口 |
| `SESSION_SECRET` | 开发自动生成 | HMAC-SHA256 会话签名密钥（**生产必填**） |
| `PUBLIC_ORIGIN` | `http://localhost:PORT` | CSRF Origin 校验锚点（生产需 `https://...`） |
| `ADMIN_TOKEN` | 无 | 全局管理员令牌（`X-Admin-Token`） |
| `MAX_PADS` | `50` | 实例活跃 Pad 上限（硬上限 `500`；回收站上限为 `2 × MAX_PADS`） |
| `DATA_DIR` | `./data` | SQLite 数据库与上传文件存储目录 |
| `WRITE_ACCESS_MODE` | 代码默认 `open`（`.env.example` 默认 `gated`） | 设为 `gated` 开启公网只读门控 |
| `WRITE_PASSPHRASES` | 无 | 逗号分隔写口令，格式 `<phrase>[:<days>]` |
| `TRUST_PROXY_HOPS` | `0` | 反向代理跳数（Caddy/Nginx 后设为 `1`，同时作用于 HTTP 与 WS 限流） |
| `FILE_TTL_HOURS` | `72` | 未被正文引用的上传文件过期小时数 |
| `TRASH_TTL_DAYS` | `30` | 回收站保留天数 |
| `MAX_STORAGE_BYTES` | `2GB` | 实例级与 `MAX_STORAGE_BYTES_PER_USER`（512MB）存储配额 |
| `CONVERT_MAX_BYTES` | `104857600` | 单文件转换与归档解压总上限（100MB） |

---

## API 概览

| 模块 | 端点 |
|---|---|
| **认证** | `POST /api/auth/register` · `POST /api/auth/verify` · `GET/PATCH /api/auth/me` · `POST /api/auth/logout` |
| **状态与搜索** | `GET /api/state` · `GET /api/search?q=<terms>` |
| **Pad 与历史** | `POST /api/pads` · `GET /api/pads/:id` · `PATCH /api/pads/:id` · `PUT/POST /api/pads/:id/text` · `DELETE /api/pads/:id` · `POST /api/pads/:id/password` · `POST /api/pads/:id/unlock` · `GET /api/pads/:id/revisions` · `GET /api/pads/:id/revisions/:rid` · `POST /api/pads/:id/revisions/:rid/restore` |
| **回收站** | `GET /api/trash` · `POST /api/trash/:id/restore` · `DELETE /api/trash/:id` |
| **文件与转换** | `POST /api/upload` · `GET /api/files/:id` · `DELETE /api/files/:id` · `DELETE /api/files` · `GET /api/convert/capabilities` · `POST /api/convert/:fileId` |
| **邀请与写门控** | `POST /api/invitations` · `POST /api/invitations/redeem` · `DELETE /api/invitations/:token` · `GET /api/write-access/status` · `POST /api/write-access/redeem` · `DELETE /api/write-access/release` · `GET /api/members` · `POST/DELETE /api/members/:code/write` |
| **健康探针** | `GET /api/health`（进程存活，不查库）· `GET /api/health/ready`（数据库连通与启动完整性检查，异常返回 503） |

> 所有加锁 Pad 的解令牌均只接受 `X-Pad-Token` 请求头（多 token 用逗号分隔）或 WebSocket 首包 `{ type: 'auth', padToken }`，禁止放在 query string 中。

---

## 测试与基准

```bash
npm run typecheck         # TypeScript 类型检查
npm run lint              # ESLint（全端 JS/TS + Worker/脚本 + safeClose 强制规则）
npm run format:check      # Prettier 格式检查
npm test                  # 86 个集成测试（node:test，真实子进程）
npm run build && npm run test:e2e   # 30 个 Playwright E2E（桌面 + 移动断点）
npm run bench             # 同机性能基准（--quick 可快速采样，不进 CI）
```

---

## 相关文档

- [SECURITY.md](SECURITY.md) — 安全政策、漏洞私密上报渠道与纵深防御边界说明
- [CONTRIBUTING.md](CONTRIBUTING.md) — 本地开发环境、零新增运行时依赖约束与贡献指南
- [CHANGELOG.md](CHANGELOG.md) — 完整版本变更记录（含 MarkItDown 上游同步明细与性能实测）
- [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) — 自托管部署、备份恢复、内存调优与故障排查手册
- [docs/batch-2026-12-titles-images-drill.md](docs/batch-2026-12-titles-images-drill.md) — Pad 标题、图片附件预览与容器备份恢复演练
- [docs/performance-and-data-security-2026-12.md](docs/performance-and-data-security-2026-12.md) — 性能基准、竞品源码对标与数据安全专项
- [docs/revision-history-and-trash.md](docs/revision-history-and-trash.md) — 修订历史与 Pad 回收站设计规格
- [docs/competitive-analysis.md](docs/competitive-analysis.md) — 同类开源项目横评与演进路线

## License

[MIT](LICENSE) © 2026 ZMT-ZGX
