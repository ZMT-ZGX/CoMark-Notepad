# Changelog

All notable changes to this project are documented in this file. Versions follow [Semantic Versioning](https://semver.org/).

## [2.0.0] - 2026-12-26

> **2.0 大版本更新 — 纯 Rust 后端全面重写**：将后端从 Node.js 22 / Express 5 全面重写为纯 Rust（`axum 0.8` + `tokio` + bundled `rusqlite`），消除 Node.js 运行时依赖并提供独立子进程隔离的文档转换与内置备份/恢复校验 CLI。**MAJOR 版本说明**：运行时与部署/运维命令变更为单一 Rust 二进制，但**原位 100% 兼容** v1.x SQLite Schema、`store.json` 迁移、`scrypt` 密码哈希、HMAC-SHA256 会话 Cookie、HTTP/WebSocket 协议与 `public/` 原生前端 + PWA。门禁：`cargo test` **52/52**、`cargo clippy --all-targets -- -D warnings` **0 警告**、上游 Node HTTP/WS 兼容测试 **72/72** + 适配转换/备份测试 **3/3**、Playwright E2E **30/30**（`--retries=0`），发布二进制约 **15 MB**。

### 破坏性 / 架构级变更（运行时与运维）

- **单二进制替代 Node.js 后端**（`Cargo.toml`、`src/main.rs`、`Dockerfile`、`docker-compose.yml`）：不再需要 Node.js 运行时与 `NODE_OPTIONS`；`Dockerfile` 切换为 `rust:1-slim-bookworm` → `debian:bookworm-slim` 多阶段构建并启用 `cargo build --release --locked`；`docker-compose.yml` 默认 `mem_limit` 收敛为 `1024m`。
- **内置 CLI 子命令替代外部脚本**（`src/backup.rs`、`src/convert/worker.rs`）：移除对 `scripts/sqlite-backup.js`、`better-sqlite3` 与 `convert-worker.js` 的依赖，统一由 `comark-notepad backup`、`comark-notepad verify-restore <incoming_dir>` 与 `comark-notepad convert-worker` 提供。
- **脚本与健康检查去 `wget` 化**（`scripts/deploy.sh`、`scripts/restore.sh`、`scripts/backup-drill.sh`、`Dockerfile`）：健康探针与容器演练统一改用 `curl -sf`；`backup-drill.sh` 重写为纯 `bash` + `curl`（宿主机经 `DRILL_STATE` 传递状态与 base64 校验）。
- **日志与配置补充**（`src/main.rs`、`.env.example`）：生产模式输出 `tracing` JSON 结构化日志，支持 `LOG_LEVEL`（兼容 `fatal`/`silent`）与更高优先级的 `RUST_LOG`，补充 `PUBLIC_DIR`、`CONVERT_MAX_CONCURRENT`、`CONVERT_WORKER_HEAP_MB` 文档说明。
- **CI 切换为 Rust 流水线**（`.github/workflows/ci.yml`）：涵盖 `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`、`bash -n scripts/*.sh`、`cargo test --locked`、`cargo build --release --locked`、Docker 构建就绪探测与 `backup-drill.sh` 演练。

### 协议兼容性与安全加固

- **HTTP 路由、响应头与校验对齐**（`src/routes/mod.rs`、`src/middleware/validate.rs`、`src/middleware/security.rs`、`src/routes/files.rs`）：
  - 补齐尾斜杠路由回退、`OPTIONS`（200 + `Allow`）、错误方法返回 JSON `404`、重复 `?q=a&q=b` 搜索、`null` JSON 体视作 `{}`、`ParsedJsonBody`（限流与 CSRF 先于 JSON 对象校验）及严格 JS 安全整数边界。
  - 补齐 4 项 Helmet 头（`strict-transport-security`、`origin-agent-cluster`、`x-download-options`、`x-xss-protection`）、`RateLimit-Policy` 与 429 `Retry-After`；`/vendor/*` 仅对 2xx 施加 7 天缓存；`html_cache_middleware` 在 `304` 上保留 `no-store`。
  - `GET /api/files/:id` 补齐 `Accept-Ranges: bytes`、单区间 `Range`（`206` / `416`）、`ETag`、`Last-Modified` 与 `If-None-Match` / `If-Modified-Since`（`304`）。
  - 解决提前 403 multipart 上传丢弃请求体导致的 `EPIPE`（排空最多 256 KiB 尾部），负 `padId` 严格返回 `404`；`parse_cookies_from_headers` 与 `extract_pad_tokens` 兼容 HTTP/2 拆分多条同名请求头；`expiresInHours` 序列化为 JSON 整数；`Internal Server Error` 首字母规范化。
- **WebSocket 稳定性与关闭帧保障**（`src/ws/connections.rs`、`src/ws/handlers.rs`、`src/ws/mod.rs`）：
  - 支持任意非 `/api` 路径 WS 升级（帧上限 2 MiB），加锁 Pad `auth` 握手期间回复 `Ping`/`Pong`。
  - 关闭信号改走独立不可丢弃的 `watch::Sender<Option<WsCloseSignal>>`（`select! biased` 优先于 1024 容量发送队列），并新增 `send_and_close` 确保发送队列饱和时仍先发出 `write-denied` 文本帧再发 `Close(4405)`。
- **数据层与算法修复**（`src/state.rs`、`src/utils/dmp.rs`、`src/db/pads.rs`、`src/backup.rs`）：
  - 降级 DB 启动仍尝试从 `revoked_tokens` 恢复已吊销会话令牌；`match_bitap` 修复阈值外远距离精确匹配误命中及分词/空行边界；`like_snippet` 修复土耳其语 `İ` 等多字节大小写折叠切片问题；收紧 `verify_snapshot` 表存在性、文件名白名单及负数大小校验。

### 纯 Rust 文档转换引擎升级

- **子进程隔离与内存限额**（`src/convert/worker.rs`、`src/services/convert_service.rs`）：单线程 `convert-worker` 在 Unix 下施加 `RLIMIT_AS = (max(64, CONVERT_WORKER_HEAP_MB) + 128) MiB`，父进程通过 `kill_on_drop` 超时强杀并立即释放并发槽与文件锁，自动清理 `.md.part` 临时文件。
- **归档与格式解析修复**（`src/convert/`）：
  - `archive.rs` 新增 ZIP64 EOCD Locator / EOCD / Extra Field `0x0001` 解析并维持两层 ZIP 炸弹上限。
  - `xlsx.rs` 支持 `date1904`、样式日期序列化为 ISO-8601（实测 `45658` → `2025-01-01`）、跳过 `<rPh>` 注音、忽略虚高 `<dimension ref>` 并规范化相对/反斜杠关系路径。
  - `docx.rs` 支持 `word/styles.xml`（含 `basedOn`/`outlineLvl`）、`word/numbering.xml`（有序/无序/多级列表）、脚注尾注、嵌套 `<w:p>` 栈、跳过 `<mc:Fallback>`/`<w:del>` 及行内空白外置。
  - `html.rs` 补齐嵌套列表与 `<ol start>`、多反引号行内代码、语义块分隔、安全 Markdown 转义、无分号/零填充数字实体解码及表格错误透传。
  - `pdf.rs` 扫描前 1024 字节 `%PDF-` 偏移、尝试空密码解密、支持 `Do` Form XObject（深度上限与循环检测）、`/Differences` 字形映射与按 Y 阈值合并同行字体切换（实测 Chrome PDF 行内粗体保持同行）。
  - `csv_table.rs` 与 `pptx.rs` 修复 EOF 尾行边界与数字实体长度上限问题。

### 文档与回归测试

- **全面更新文档体系**：重构中英文项目介绍页（[README.md](README.md)、[README.en.md](README.en.md)），更新 [CHANGELOG.md](CHANGELOG.md)、[SECURITY.md](SECURITY.md)、[CONTRIBUTING.md](CONTRIBUTING.md)、[AGENTS.md](AGENTS.md)、[docs/DEPLOYMENT.md](docs/DEPLOYMENT.md)（含 v1.x 平滑升级指引），并在 4 份历史专项文档顶部标注 v2.0.0 归档说明。
- **新增 Rust 回归测试**（`tests/review_regressions.rs`）：补充提前 403 multipart 排空、DMP 越界拒配、降级 DB 令牌吊销、多条 Cookie/X-Pad-Token、WS 2 MiB 与队列满强关、`convert-worker` 子进程与超时释放、HTTP Range/304/尾斜杠/Helmet/重试头、ZIP64/XLSX/DOCX/HTML/PDF 以及 `verify-restore` CLI 退出码等全套测试（共 **52** 项）。

## [1.9.0] - 2026-12-08

> 为了什么：在不引入任何新运行时依赖的前提下，补齐重度用户的 Markdown 写作手感、高并发下无重叠冲突的自动融合能力、面向多手记的知识组织体验以及零依赖极简 PWA，同时完善开源项目信任文档与真实界面展示。MINOR 版本：向下兼容既有协议与数据库（自动补列迁移，默认 `MAX_PADS=50`），无破坏性变更。门禁：集成测试 **86/86**、Playwright E2E **30/30**、`npm audit` **0** 漏洞。

### 编辑器手感、双链补全与桌面分栏预览

- **Markdown 格式工具栏与原生撤销栈**（[index.html](public/index.html)、[editor-ux.js](public/js/editor-ux.js)、[write-access.js](public/js/write-access.js)）：顶置紧凑工具栏提供标题循环、粗体、斜体、删除线、行内代码、代码块、列表、任务清单、引用、链接与表格插入；通过 `document.execCommand('insertText')` 优先替换以保留原生 `Ctrl/⌘+Z` 撤销栈，并在只读门控下自动禁用格式按钮。
- **智能键位与双链补全**：支持 `Tab`/`Shift+Tab` 缩进反缩进、回车自动延续无序/有序/任务清单与引用块（空前缀回车退出列表）、选中文字包裹（`* _ ~ \` [ ( "`）、`Alt+↑/↓` 移动行、`Ctrl/⌘+B` 粗体、`Ctrl/⌘+Shift+D` 复制行、`Ctrl/⌘+/` 切换任务勾选与 `[[` 双链自动补全（完整放行 IME 中文输入）。
- **桌面端分栏实时预览**：`>= 900px` 宽屏支持切换分栏预览（`Ctrl/⌘+Shift+V`，状态持久化至 `localStorage`），防抖 120ms 复用 [preview.js](public/js/preview.js) 的 DOMPurify 净化管线与 `[[wiki link]]` 跳转渲染，支持双向比例滚动同步。

### 高并发 OT 合并与协同光标行号

- **服务端不相交区间 OT Rebase**（[otRebase.ts](src/utils/otRebase.ts)、[padService.ts](src/services/padService.ts)）：维护每份手记近 16 个版本正文快照，当收到 `baseVersion` 落后但修改区间与服务端严格分离（至少相隔 1 个未改动字符）的 `patch` 时，自动重排生成合并正文并在 `patch-ack` 返回 `{ rebased: true, text }`；重叠或相邻边界写仍严格走 `patch-nack` 保护。
- **前端重合与 NACK 抖动重试**（[ws.js](public/js/ws.js)、[text-sync.js](public/js/text-sync.js)、[core.js](public/js/core.js)）：收到 `rebased` 回执后将 ACK 期间滞后本地 delta 安全合并至服务端权威文本；遇 `patch-nack` 时采用 30–120ms 随机抖动退避重试（最多 3 次）后再回退 HTTP。
- **实时行号徽标与跳转**（[validate.ts](src/ws/validate.ts)、[handlers.ts](src/ws/handlers.ts)、[presence.js](public/js/presence.js)）：校验（`1..100000`）并广播 1-based `line` 光标行号，头部协作者芯片显示 `L<line>` 徽标并支持点击滚动跳转到对方所在行。

### 信息组织能力与可配置容量

- **数据库与 API 扩展**（[sqlite.ts](src/db/sqlite.ts)、[pads.ts](src/db/pads.ts)、[padTitle.ts](src/utils/padTitle.ts)、[validators/](src/validators/)、[routes/pads.ts](src/routes/pads.ts)、[padService.ts](src/services/padService.ts)）：为 `pads` 增加 `folder`（<=40 字符）、`tags`（去 `#`、大小写去重、最多 8 个）与 `pinned`（置顶）；`PATCH /api/pads/:id` 升级为统一元信息接口；加锁手记未解锁前在 `/api/state`、`/api/search`、`/api/trash` 与公开 WS 事件中严格隐藏全部组织字段。
- **组织抽屉、双向链接与筛选搜索**（[organizer.js](public/js/organizer.js)、[pads.js](public/js/pads.js)、[search.js](public/js/search.js)、[style.css](public/style.css)）：顶栏标签页按置顶优先排序并用 `.pinned::before` 角标展示；滑出式组织抽屉（`Ctrl/⌘+Shift+O`）提供置顶/文件夹分组、标签芯片过滤与 `[[...]]` 反向链接跳转；全文搜索新增 `tag:` 与 `folder:` 前缀筛选；支持环境变量 `MAX_PADS`（[config.ts](src/config.ts)、[.env.example](.env.example)，默认 `50`，硬上限 `500`）。

### 极简零依赖 PWA 与开源信任基线

- **App Shell PWA 与安全离线快照**（[icon.svg](public/icon.svg)、[manifest.json](public/manifest.json)、[sw.js](public/sw.js)、[app.ts](src/app.ts)、[app.js](public/app.js)）：提供独立 Web App Manifest 与 Network-First + Cache Fallback Service Worker（严格跳过 `/api/*` 与 `/sw.js`，`/sw.js` 下发 `no-cache`，CSP 补充 `manifestSrc`/`workerSrc` `'self'`）；[core.js](public/js/core.js) 仅对未加锁手记保存有上限（20 份 LRU）的本地离线正文快照，手记一旦设密或删除立即擦除离线缓存。
- **开源信任三件套与真实截图**：新增 [SECURITY.md](SECURITY.md) 与 [CONTRIBUTING.md](CONTRIBUTING.md)；补充桌面分栏、组织抽屉、移动端 3 张 2x Playwright 实机截图（`docs/screenshots/`）并更新中英文 `README`、`AGENTS.md` 与 `docs/DEPLOYMENT.md`。
- **测试扩展**：新增 3 项并发 OT/行号集成测试、2 项组织/零泄漏/PWA 冒烟测试与 2 项编辑器手感及组织工作流 E2E 测试（共 **86** 项集成测试 + **30** 项 E2E 测试）。

## [1.8.0] - 2026-12-08

> 为了什么：围绕自托管公网部署安全性、低开销高并发性能与零冗余架构做一次系统性收口与全栈安全漏洞清零。MINOR 版本：包含安全默认策略与依赖基线升级（DOMPurify 3.5.1、Node >=22.3.0、`.env.example` 默认 `gated`、撤回邀请豁免写门控、`X-Admin-Token` 纯内存化、界面开放邀请/成员/昵称入口），门禁：集成测试 **81/81**（10 套件聚合去冗）、Playwright E2E **28/28**、`npm audit` **0** 漏洞。

### 安全加固与缺陷修复（全栈）

- **后端鉴权、校验与路由边界**（[src/middlewares/](src/middlewares/)、[src/routes/](src/routes/)、[src/validators/](src/validators/)）：
  - 文件下载由 MIME 黑名单收紧为安全白名单并强制 `Cache-Control: private, no-store`，异常回退清理敏感响应头；`DELETE /api/files/:id` 鉴权先于解锁校验。
  - 规范化 `EXPLICIT_PUBLIC_ORIGIN`、空 Origin fail-closed 拦截、补全 `127.0.0.0/8` 与 hex IPv6-mapped IPv4 私网识别，并在披露 Pad 锁状态前校验访问权限；`parseCookies` 按 RFC 6265 取首值，`isAdmin` 双方先 SHA-256 哈希再常量时间比对。
  - 收紧 `expiresInDays`（`>= 1` 且上限截断）、注销 Token 按实际过期时间写入吊销表、限制无主文件回退删除权；`NumberField`/`parsePositiveIntId` 引入安全整数与上界防护，健康探针豁免通用限流，`/api` 统一返回 JSON 404，关停期间按库完整性保护收口并补全超时 `.part` 临时文件清理。
  - `DELETE /api/invitations/:token` 从 `writeGate` 豁免，保证权限过期或主动释放写权限的用户仍可撤回自己发出的邀请（写门控路径调整为 14 条 HTTP + WS `patch`）。
- **数据层、服务与 WebSocket**（[src/db/](src/db/)、[src/services/](src/services/)、[src/ws/](src/ws/)）：
  - SQLite 正文/密码更新强制 `AND deleted_at IS NULL` 与密码 CAS 约束，补齐原子 `purgeTrashedPad(id)`，限制预编译语句缓存规模并防止重复索引调度。
  - 上传写配额改在流式落盘早期校验、修复 `FileService` `.part` 句柄泄漏、Worker 超时终止显式等待（2s race）与 `file-added` 按私有 Pad 权限过滤广播；修复 `patchReceipts` 按 `padId:userId:opId` 隔离与 `WriteAccessService` 毫秒阈值/不降级高权限问题。
  - WebSocket 增加跨连接补丁令牌桶、会话/授权过期断连（`4401`/`4404`/`text_too_long`）、锁握手占用至 `close` 与 2s 强制回收、心跳单连接异常隔离与单帧/控制帧限流。
- **Worker 与运维配置**（[convert-worker.js](convert-worker.js)、[scripts/](scripts/)、[Dockerfile](Dockerfile)、[docker-compose.yml](docker-compose.yml)、[Caddyfile](Caddyfile)）：
  - Worker 先校验 ZIP 条目上限、按实际解压字节约束膨胀率、构建纯净 ZIP 时跳过冗余缓存、拦截稀疏 XLSX 超大坐标炸弹（`assertSafeXlsxWorksheetXml`）、修复线性行尾裁剪与 PPTX XML 解析、`sanitizeMarkdownUrl` 与动态反引号围栏、EXIF TIFF 指针越界防护以及 PDF 禁用 `isEvalSupported`。
  - 加固备份/恢复/部署脚本参数校验与容器最小权限，移除 [docker-compose.yml](docker-compose.yml) 中误覆盖资源上限的重复 YAML 键。
- **前端预览、同步与交互修复**（[public/js/](public/js/)、[public/index.html](public/index.html)、[public/style.css](public/style.css)）：
  - 升级浏览器端 DOMPurify 至 `3.5.1`（SHA-512 校验），限制危险标签/属性、过滤链接协议与内部哈希跳转、保留离线粘贴栅格图渲染与任务列表复选框、去重并发加载附件图片并设 2MB 预览上限。
  - 同步层实现锁定 Pad 队列 fail-closed、`hello` 后才公告恢复同步、连接/Pad 作用域隔离、>180K 补丁回落 HTTP、4xx 非重试止损、`applyPatchNack` 三路合并、有序 `pendingRemoteOps` 队列、`baseText`/`baseVersion` 离线持久化及 `beforeunload`+`pagehide` 协同刷新。
  - 历史/成员/搜索/标签菜单全量迁移为纯 DOM API 构造（零 `innerHTML` 拼接），补齐并发请求序号门控、弹窗焦点陷阱与 iOS 滚动锁、只读态拖拽/粘贴/快捷键拦截、`gestures.js` 改用被动原生触摸滑动并修复移动端顶栏与暗色对比度。

### 精简与性能优化

- 移除运行时未使用的 `zod`（[package.json](package.json) / [package-lock.json](package-lock.json)）与未使用的 `@types/better-sqlite3`、`src/auth/password.ts`、`src/db/migrate.ts`、`src/db/store.ts` 等历史遗留模块与过时规划文档，统一由零依赖 [src/validators/schema.ts](src/validators/schema.ts) 承担入参校验。
- 重构并整合 10 个集成测试套件（消除重复服务器拉起与串行等待），补齐认证/文件/软删除/404 与 Worker 防护回归用例（共 **81** 项集成测试 + **28** 项 E2E 测试，覆盖不变、耗时显著下降）。

### 依赖、运维与 CI 基线升级

- 运行环境与镜像升级为 **Node.js `>=22.3.0`**；[Dockerfile](Dockerfile) 基础镜像（`node:22-alpine`）与 [docker-compose.yml](docker-compose.yml) Caddy 镜像（`caddy:2-alpine`）全部锁定 SHA-256 digest；[ci.yml](.github/workflows/ci.yml) 将 GitHub Actions 锁定至 `v4.4.0` commit SHA 并收敛测试矩阵为 Node 22。
- 扩展 [eslint.config.mjs](eslint.config.mjs) 与 `npm run lint` 覆盖后端 `src/`、前端 [app.js](public/app.js)/[public/js/](public/js/)、[convert-worker.js](convert-worker.js) 及 `scripts/`。

### 产品入口与配置

- [.env.example](.env.example) 默认示例调整为 `WRITE_ACCESS_MODE=gated`；[index.html](public/index.html) 正式开放顶栏 `#invite-btn` / `#members-btn` / `#profile-btn` 按钮（同步收紧移动端顶栏尺寸并刷新静态资源版本至 `style.css?v=28`、`purify.min.js?v=3.5.1`、`app.js?v=24`）；[write-access.js](public/js/write-access.js) 将 `X-Admin-Token` 改为纯内存持有。

## [1.7.0] - 2026-12-05

> 为了什么：将前端全面升级为 Google Material Design 3 风格并深度适配 Android 与 iOS 移动设备，同时完成全栈安全与并发缺陷审计加固。MINOR 版本：新增完整移动端体验与安全防御能力，无破坏性协议变更。门禁：集成测试 **170/170**、E2E **28/28**。

### 前端 Google Material Design 3 重置

- **MD3 色彩与表面系统**（[public/style.css](public/style.css)、[public/index.html](public/index.html)）：重构浅色（`#f8f9fa` 画布、`#ffffff` 纸张、Google 蓝 `#1a73e8`）与深色（`#131314` 背景、`#1e1f20` 表面、`#8ab4f8` 主色）设计令牌，支持 `auto` 系统跟随；取消全大写与旧式极简黑白样式，替换为半透明毛玻璃顶栏、胶囊标签页、纸张编辑卡、Google Drive 风格共享文件卡片、MD3 圆角对话框及 Snackbar 风格 Toast。
- **品牌标识与资源版本**：更新 Google 蓝圆角文档 SVG 品牌标与 Favicon，刷新静态资源缓存参数为 `style.css?v=27` / `app.js?v=23`。

### Android 与 iOS 移动端适配

- **系统集成与安全区**：[index.html](public/index.html) 新增 `theme-color` 与 `mobile-web-app-capable`，[theme.js](public/js/theme.js) 随主题动态切换 `theme-color`（`#f8f9fa` / `#131314`）并安全包裹 `localStorage`；所有顶栏、主内容、横幅、弹窗及 Toast 全面支持 `env(safe-area-inset-*)`。
- **触控与防误触体验**：移动端 `<textarea>` 与 `<input>` 字号保持 `>= 16px` 防止 iOS Safari 聚焦自动缩放；触屏端 `.file-actions` 始终常显；按钮热区扩大至 `38px–44px` 并开启 `touch-action: manipulation`；标签页禁止长按选词弹窗并将长按防误触延时调整至 `400ms`（[pads.js](public/js/pads.js)）。
- **软键盘、滚动锁与下载**：[app.js](public/app.js) 监听 `visualViewport.resize` 实时同步 `--vvh` 变量防止软键盘遮挡弹窗与编辑器；[modal-manager.js](public/js/modal-manager.js) 维护 `body.modal-open` 防背景滚动穿透，[gestures.js](public/js/gestures.js) 改用 `hasOpenModal()` 覆盖全部弹窗；[export.js](public/js/export.js) 与 [files.js](public/js/files.js) 兼容 iOS Safari Blob 下载。

### 安全漏洞与缺陷审计修复

- **WebSocket 与加密校验抗崩溃加固（Critical）**：[crypto.ts](src/utils/crypto.ts) 修复 `verifySessionToken()` 仅比对字符串长度导致多字节 Cookie 抛出 `RangeError` 的问题及 `verifyPassword()` 派生长度校验；[ws/index.ts](src/ws/index.ts) 入口前置 `error` 监听并包裹 `try/catch` 防止畸形 URL / 握手帧崩溃服务。
- **ZIP 炸弹解析器差异防御（Critical）**：[convert-worker.js](convert-worker.js) 新增 `sanitizeArchive()` 严格按受限预算单次解压并重构纯净 ZIP 后再交由解析器处理，拦截未登记在 Central Directory 的隐藏 Local File Header 与零压缩长度伪造条目。
- **Origin 校验与连接池抗 DoS（High）**：[security.ts](src/middlewares/security.ts) 为 IPv6 私有网段校验加入 `net.isIPv6()` 防止 `fc*`/`fd*` 公网域名绕过；[ws/index.ts](src/ws/index.ts) 将 `reserve()` 延后至同步准入校验之后并即时释放失败握手配额。
- **权限隔离、资源清理与前端并发修复（Medium / Low）**：
  - 登出立即关闭对应 WS 连接并在心跳复核已吊销会话与过期解锁令牌（[routes/auth.ts](src/routes/auth.ts)、[ws/index.ts](src/ws/index.ts)）。
  - `setPassword()` 保留作者当前 WS 连接授权；私有 Pad 事件按权限过滤广播（`broadcastPadEvent`）；回收站恢复校验 `MAX_PADS` 上限（[padService.ts](src/services/padService.ts)、[ws/broadcast.ts](src/ws/broadcast.ts)）。
  - 上传/转换异常兜底与孤儿文件清理（[fileService.ts](src/services/fileService.ts)、[convertService.ts](src/services/convertService.ts)）；下载接口增加 `Content-Security-Policy: sandbox` 并降级危险脚本/HTML MIME（[routes/files.ts](src/routes/files.ts)）；删除 Pad 清理 `pendingSearchSync`（[db/pads.ts](src/db/pads.ts)）；`parseCookies` 防原型污染（[middlewares/auth.ts](src/middlewares/auth.ts)）。
  - 前端修复写权限解锁后重连 WS（[write-access.js](public/js/write-access.js)）、`Ctrl/⌘+Shift+F` 搜索框重复监听（[search.js](public/js/search.js)、[shortcuts.js](public/js/shortcuts.js)）、历史预览切 Pad 竞态（[history.js](public/js/history.js)）与卸载保活携带 `baseVersion`（[export.js](public/js/export.js)）。
- **回归测试补齐**（[tests/convert.test.js](tests/convert.test.js)、[tests/smoke.test.js](tests/smoke.test.js)）：新增 ZIP 解析器差异、多字节 Cookie、IPv6 Origin 域名伪造、畸形 WS URL、设密保活、私有广播隔离、回收站 `MAX_PADS` 上限与下载沙箱响应头等 8 项回归用例。

## [1.6.0] - 2026-12-05

> 为了什么：紧跟 `microsoft/markitdown` 上游格式修复、压低转换 Worker 内存与冷启动开销、清理仓库历史遗留与失效外链，并重写中英文 GitHub 介绍页。MINOR 版本：增强转换兼容性并精简包结构，无破坏性协议变更。门禁：集成测试 **162/162**、E2E **28/28**。

### 转换器同步：`microsoft/markitdown` `v0.1.8b1` → `v0.1.10`（2026-12-03）

逐项核对 `microsoft/markitdown` 从 `v0.1.8b1`（68 个提交）到最新 `v0.1.10` 的全部变更：上游大量改动面向 YouTube/Wikipedia/RSS/EPUB/MSG/Azure Content Understanding/OCR 插件/MCP Server，均不在 CoMark 本地 14 扩展名转换范围内；以下 **5 项**直接适用于本项目的格式修复已同步至 `convert-worker.js`，另有 **3 项**验证已天然具备并补齐对应上游回归断言：

1. **CSV 纯 CR 行尾解析（`markitdown#2412`）** — `parseCsv()` 原先仅在 `\n` 分行并忽略 `\r`，导出自旧版 Mac Excel 的纯 `\r` CSV 会塌成单行。现统一支持 `\r\n`、`\r` 与 `\n` 行尾。
2. **CSV 反斜杠+竖线转义（`markitdown#2464`）** — `escapeTableCell()` 改用 `/(?<!\\)(\\*)\|/g`，先将紧邻 `|` 的前导反斜杠加倍再转义 `|`，避免字面 `a\|b` 还原出错及正则回溯。
3. **CSV 批量清理外层/表头后空行（`markitdown@f0c5d01`）** — `trimOuterBlankRows()` 由逐行 `shift`/`splice`（$O(n^2)$）改为指针定位 + 三段批量 `splice`（$O(n)$）。
4. **HTML `<img data-src>` 优先于占位 `data:` URI（`markitdown#2417`）** — 懒加载网页常见 `src="data:image/gif;base64,..."` 占位图配真实 `data-src`；`safeImage` 规则现优先选用 `data-src` 后再做危险协议（`javascript:`/`data:`/`vbscript:`）过滤。
5. **HTML 保留 `<strike>` 与内联 `line-through` 删除线（`markitdown#2342`）** — 新增 `strikeCompat` 规则，将 `<strike>` 与 `style="text-decoration: ...line-through..."` 转为 `~~...~~`。
6. **已核对并补齐上游回归断言（无需改逻辑）**：`markitdown#2430`（CSV 按最宽行补齐列数，已有实现）、`markitdown#2427`/`#2442`（PPTX 空标题不输出 `##`、仅含页码/空白的 notesSlide 不输出 `Notes:`，已有实现）。
7. **归档/PDF 资源限制对照（`markitdown#2947`/`#2951`）**：CoMark `convert-worker.js` 已有两层 ZIP 炸弹流式校验（上限跟随 `CONVERT_MAX_BYTES`）与 `CONVERT_WORKER_HEAP_MB` + `CONVERT_TIMEOUT_MS` 隔离，无需照搬 Python `pdfminer` 字符预算参数。

### 性能与系统占用优化（同机实测）

1. **`convert-worker.js` 按格式懒加载重依赖** — 移除顶层对 `mammoth`、`pdf-parse`、`turndown`、`@joplin/turndown-plugin-gfm`、`read-excel-file/node`、`adm-zip` 的同步 `require`（实测全部加载耗时 `312 ms`、基线 RSS 从 `47.5 MB` 升至 `118.5 MB`，即 `+71 MB`）。改造后轻量格式（CSV / TXT / JSON / XML / YAML / 图片）不再加载任何重型解析库，单 Worker 转换耗时实测对比：
   - `csv-1`（首次启动）：`152.9 ms` → **`14.0 ms`**（**-91%**）
   - `csv-2`（热缓存）：`71.1 ms` → **`11.9 ms`**（**-83%**）
   - `html-1`（仅按需加载 Turndown）：`72.4 ms` → **`23.0 ms`**（**-68%**）
   - `tests/convert.test.js` 全套 **27** 个测试总耗时从数秒降至 **1.02 s**。
2. **`convertService.ts` 独立 `ArrayBuffer` 零拷贝移交** — `_convertInWorker` 对独占底层 `ArrayBuffer` 的上传缓冲通过 `Worker(..., { transferList: [buffer.buffer] })` 直接转移所有权，消除大文件跨线程结构化克隆时的主进程+Worker 双份内存峰值。
3. **`logger.ts` `pino-pretty` 安全解析防呆** — 非生产环境下先用 `require.resolve('pino-pretty')` 校验存在性再启用美化传输，避免裁剪镜像或精简安装遗漏 `NODE_ENV=production` 时启动报错。

### 精简与清理

- **移除硬编码定制链接与失效字体请求** — 清理 `public/index.html` 顶部的 `English Hub` 返回链接与持续 404 的 `/fonts/misans/misans.css` 引用，同步删除 `public/style.css` 对应样式与 `public/js/core.js` 未使用的 `previewTargetId` 状态字段（资源缓存版本号递增至 `style.css?v=26` / `app.js?v=22`）。
- **`pino-pretty` 移至 `devDependencies`** — 生产环境输出 JSON 结构化日志，配合 `logger.ts` 安全解析防呆，生产镜像经 `npm prune --omit=dev` 不再打包开发环境日志美化依赖。
- **清理过时根目录草稿** — 移除早期单文件阶段遗留的 `code-review.md` 与 `context.md`。

### 文档与测试

- **双语 GitHub 介绍页重写** — 重写 [README.md](README.md)（简体中文）并新增 [README.en.md](README.en.md)（英文），顶部互链；精简冗余历史流水账，补全核心定位、架构图、快捷键与 API 概览。
- **新增转换回归测试 7 例**（`tests/convert.test.js` 20 → **27**，全量集成测试 155 → **162/162**）：覆盖 `markitdown#2412/#2430/#2464/#2417/#2342/#2427/#2442` 与 `Worker transferList` 零拷贝移交验证。

## [1.5.0] - 2026-12-05

> 为了什么：把「Pad 名字、粘贴截图、容器真恢复、关键交互 E2E」四块缺口补齐并纳入发布门禁。MINOR 版本：新增用户可见功能（Pad 显式/推导标题、粘贴图片走附件 + 正文 Markdown 预览）与真实容器演练 CI，无破坏性协议变更。门禁：集成测试 **155/155**、E2E **28/28**。设计细节见 `docs/batch-2026-12-titles-images-drill.md`。

### 新增与改进

1. **Pad 标题与双路径标题搜索**
   - 有效标题按「显式标题（`pads.title`）→ 正文首行去除 Markdown 装饰后的推导标题（跳过纯图片行，≤30 字加 `…`）→ 编号回退」决定；浏览器标签标题与导出文件名（过滤非法字符）同步跟随。
   - 上锁 Pad 在未持有效 `X-Pad-Token` 时，`title` 在 `/api/state`、`/api/search`、`/api/trash` 中一律返回 `null`；未命名 Pad 首行变动经 `FTS_SYNC_DEBOUNCE_MS` 去抖后广播 `pad-updated`（帧内不携带标题），关停时通过 `PadService.clearTitleTimers()` 清理定时器。
   - 新增 `PATCH /api/pads/:id`（`canManagePad` 权限 + `requireWriteAccess` 门控，门控写路径 14 → **15 HTTP** + 1 WS = **16**；控制字符转空格、折叠空白、空串清除显式标题、超 80 字返回 400）。
   - `pad_search.title` 写入显式标题并与 `pads` 事务同步（FTS 节流更新仅刷新 `content`，保留 `title`）；`bm25` 权重向标题倾斜（`8.0`），1–2 字符短词 LIKE 路径同步检索 `s.title`。
   - 前端：标签右键 / 长按菜单新增「重命名」（桌面端支持双击标签），长标题省略号截断 + 悬停完整提示，编辑首行实时更新当前标签与 `pad.title`；搜索结果与回收站列表展示标题。
2. **粘贴图片改走附件 + 正文 Markdown 预览**
   - 编辑器粘贴图片优先走 `POST /api/upload` 上传为当前 Pad 附件，并在光标处通过 `setEditorText()` 插入 `![<文件名>](/api/files/<id>)`（天然受 `pad_file_refs` 引用保护）；上传期间切换 Pad、失锁或处于只读态会取消插入，IME 组合输入期间延迟到 `compositionend` 后落盘；断网或网络错误时对安全图片类型（≤ ~56KB）回退内嵌 `data:` URL，服务端拒绝上传则弹窗提示且保持正文不变。
   - 新增头部「预览」按钮与快捷键 `Ctrl/⌘ + Shift + P`，复用 `marked` + `DOMPurify` + 目录生成弹窗展示当前正文的只读 Markdown 快照；`/api/files/<id>` 图片通过带 `X-Pad-Token` 的 `fetch` 转为 `blob:` URL 渲染（令牌不进 URL），关闭或重渲染时自动中止请求并释放 `blob:` URL。
3. **修复 `restore.sh` 并建立真实容器备份恢复演练 CI**
   - 修复 `scripts/restore.sh` 在停机后对目标容器执行 `docker exec` 必然失败并遗留旧 `-wal`/`-shm` 的缺陷：改用 `--network none --read-only` 的临时容器挂载同一 `/app/data` 卷，停机前完成 `.db` 完整性/`files` 校验与归档条目安全过滤（拒绝链接与越界路径），停机后统一属主与权限、原子替换并清理 WAL/SHM，失败自动回滚；脚本同步适配 `node:20-alpine` BusyBox 工具链（`sleep 86400`、`mv -f`、`tar -tvzf` + `NF==6`、`tar -xzof` + 显式 `chmod`）。
   - 新增 `scripts/backup-drill.sh` 与 CI `backup-restore` 任务：起隔离 Compose 服务造数据（含正文、显式标题、写权限与附件）→ 跑 `backup.sh` → 篡改数据并释放写权限 → 跑 `restore.sh` → 等待就绪探针 → 校验恢复后正文、标题、附件字节一致且恢复后写入/上传可用。

### 修复（E2E 与验证过程发现）

- **`public/vendor/diff_match_patch.js` 泄露全局 `module`/`exports`** — 该文件在 `index.html` 首位加载时直接声明了全局 `var module` / `var exports`，导致随后加载的 `marked.min.js`、`purify.min.js`、`alloy_finger.js` 误入 CommonJS 分支，`window.marked` / `window.DOMPurify` / `window.AlloyFinger` 在浏览器中为 `undefined`（预览一直退化为 `<pre>` 纯文本）。现将 `diff_match_patch.js` 包裹进 IIFE，仅暴露 `window.diff_match_patch`。
- **点前缀 `DATA_DIR` 下文件下载返回 500** — `src/routes/files.ts` 的 `res.sendFile(filepath)` 默认 `dotfiles: 'ignore'`，当 `DATA_DIR` 路径包含 `.` 开头的目录段（如 `tests/e2e/.e2e-data-dir` 或 `~/.local/...`）时 `send` 抛出 `NotFoundError`（非 `ENOENT`）落入 500。现改为 `res.sendFile(filepath, { dotfiles: 'allow' }, ...)`（路径已由 `fileService.downloadFile` 严格限定为受管上传文件）。
- **E2E 测试基建加固** — `playwright.config.ts` 仅在协调进程清理一次 `.e2e-data-dir`（避免 worker 启动/重试时误删运行中服务的目录）；为 `password` / `title` / `collaboration` spec 分配独立 `X-Forwarded-For` 桶避免共享限流配额。

### 测试与门禁

- 新增集成测试 3 例（152 → **155/155**）：Pad 显式标题与锁态/搜索/清空回退、FTS 节流后标题检索保留与广播帧脱敏、回收站列表标题与加锁隐藏；`write-access.test.js` 门控清单同步覆盖至 **15 HTTP** 写路径。
- 新增 Playwright E2E 11 例（17 → **28/28**）：Pad 标题重命名与短词搜索 + 预览（桌面 1280px & 移动 390px）、粘贴图片下载字节与 `Ctrl+Shift+P` 预览 `blob:` 验证、离线小图内嵌与预览、服务端拒传保护、上传期间切换 Pad 取消插入、修订历史预览/回滚（含 `REVISION_MAX_VERSION_GAP=2`）、回收站软删恢复与历史保留、hash 路由直达与历史栈导航。

## [1.4.0] - 2026-12-05

> 为了什么：一次发版落地两件事 —— **数据可恢复性**（修订历史 + Pad 回收站）与**性能 / 数据安全专项**（对标高星项目 → 实测 → 修复）。MINOR 版本：新增用户可见功能，无破坏性协议变更。门禁：集成测试 **152/152**、E2E **17/17**、`npm audit` **0**。
>
> **部署者注意的四点**：① 启动时数据库完整性检查不过 → 实例进入只读降级（`/api/health/ready` 503、写请求 503 `DB_INTEGRITY`）；② `backup.sh` 现在校验快照，可能以退出码 1 / 2 失败 —— 这是它第一次真正告诉你备份是坏的；③ `TRUST_PROXY_HOPS` 对 WebSocket 连接上限同样生效；④ **升级后请手动跑一次 `./scripts/backup.sh`**：此前的版本在容器里根本执行不了，修复后的脚本只做过等价验证，没有在真实容器里跑过。处置见 `docs/DEPLOYMENT.md` §5 / §9。

### 性能与数据安全专项（对标调研 → 实测 → 修复）

> 为了什么：公网多用户部署下「不丢数据、不被绕过」的问题。本轮先调研同类高星项目（AFFiNE / Memos / Joplin / SiYuan / Outline / TriliumNext / Docmost / Etherpad / HedgeDoc / SilverBullet / Rustpad 等 14 个：星数快照 + 一手源码证据），再用新增的基准脚本把「哪里真的慢」量出来，然后逐项修 —— 每个结论都落到实测数字或源码行号。全文（调研、基线、逐项证据、前后对比、review 记录）见 `docs/performance-and-data-security-2026-12.md`。新增 14 例集成测试（138 → **152/152**），每例先跑红再修复。

**数据安全**

1. **反向代理后面「每 IP 10 个 WS 连接」塌缩成全站 10 个（S1）** — WS 握手走原生 HTTP `upgrade` 事件、不经过 Express，`TRUST_PROXY_HOPS` 对它从不生效：项目自带的 Caddy 部署形态下，**第 11 个并发客户端被 `1013` 拒绝**。新增 `src/utils/clientIp.ts`：按「信任 N 跳」取 `X-Forwarded-For` 从右数第 N 个地址，头里地址数不足即视为不可信（回退 socket 地址）；IPv6 复用 `express-rate-limit` 的 `ipKeyGenerator` 归一到 /56，与 HTTP 限流同一口径。回归 4 例。
2. **旧版 `store.json` 迁移后，被正文引用的附件会被启动清理删掉（S2）** — 文件引用边（`pad_file_refs`）在迁移**之前**重建，此时 `pads` 表还是空的，迁移完成后没有再刷一次；随后首轮 TTL 清理把这些「早已过期」的旧附件连行带文件删除，不可恢复。`migrateFromJSON()` 移到两个派生索引重建之前。回归 1 例。
3. **回收站里的 Pad 占用 `MAX_PADS` 配额（S3）** — 删满 50 个之后界面上一个 Pad 都没有，却无法新建，直到 30 天后过期。`count()` 只统计 `deleted_at IS NULL`；上限对活跃 Pad 依然生效。回归 1 例。
4. **搜索先截断再过滤权限（S8）** — SQL 里 `ORDER BY bm25 LIMIT 20`，路由层随后才做 `canAccessPad`：多用户实例上自己的 Pad 可能被他人的结果挤出前 20。改为把「可访问且已解锁」的 Pad 集合与短词 LIKE 条件下推进 SQL，**权限过滤先于截断**；拼接逻辑收进 `padService.search`，路由瘦成一行。代价是搜索 p50 +0.25–0.4 ms（p95 / p99 未变差）。回归 2 例。
5. **备份：脚本在容器里跑不起来，跑起来也从未被校验（S10 / S5）** — 同一根链条上的两层问题，外层是实施末期才发现的。
   - **跑不起来（S10）** — `backup.sh` 把校验脚本 `docker cp` 进容器 `/tmp/` 再执行；而 Node 的 `require` 是从**脚本所在目录**向上找依赖的，从 `/tmp` 看不到 `/app/node_modules`，第一步就以 `Cannot find module 'better-sqlite3'` 失败。自 v1.2.0 引入起一直如此，`deploy.sh` 把它降级成一行 `warning: backup failed, continuing` —— 也就是说**标准 Docker 部署下此前从未有过可用的备份**（v1.2.5 的恢复演练是在宿主机直跑脚本的，绕过了这一步）。现在脚本暂存在数据卷 `/app/data/backups/` 下（位于 `/app` 之下所以依赖可解析；以 appuser 身份写入所以清理得掉），并加了 `EXIT` trap —— 校验现在会失败，而失败不该把整份快照留在数据卷里。
   - **没被校验（S5）** — `scripts/sqlite-backup.js` 生成快照后只打印一行 ok，一个页损坏的快照要到恢复那天才发现（实测：旧脚本对损坏的库照样报 ok）。现在快照会被重新打开跑完整的 `PRAGMA integrity_check`，`files` 表逐行与附件目录比对：快照损坏 → 退出码 1；线上库仍引用而磁盘上缺失 → 退出码 2；快照之后被用户正常删除的文件只提示、不失败（回查线上库区分，拿不到线上句柄时按最坏情况处理）。
   - 回归 5 例（`tests/integrity.test.js`）。**修复后的 `backup.sh` 没有在真实容器里验证过**（开发机没有 Docker）：测试钉住的是它依赖的机制与暂存位置契约，升级后请手动跑一次并确认退出码为 0。
6. **启动不检查数据库完整性（S6）** — 现在启动先跑 `PRAGMA quick_check`（实测约 0.2 ms/MB），不过则进入**只读降级**：跳过迁移与索引重建、`/api/health/ready` 503、写请求 503 `{ code: 'DB_INTEGRITY' }`、WS 补丁以 `1013` 关闭且不应用，读请求照常。带着坏库继续读写只会扩大损坏面，而存活探针对此毫无察觉。回归 1 例。
7. **两处直接 `ws.close()`（S4）** — 设密码后踢出其他端、吊销邀请后断连，两处绕过了 `safeClose()` 且外面套着空 `catch`。已改；并在 `eslint.config.mjs` 加 `no-restricted-syntax` 规则，把这条 AGENTS.md 里的约束变成机器强制（pre-commit 的 lint-staged + CI），`src/ws/close.ts` 是唯一豁免 —— 规则写在文档里仍被违反了两次。
8. **吊销令牌落库失败被静默吞掉（S7）** — 退出登录时 SQLite 写失败只在内存里生效，重启后该令牌重新生效。现在记 `logger.warn` 并明说后果。
9. **依赖安全公告（S9）** — `npm audit` 17 项（2 critical / 5 high / 10 moderate）→ **0**。运行时相关的几条都正对着本项目赖以防护的机制：`proxy-addr` IP 伪造（critical，正是 `TRUST_PROXY_HOPS` 的解析器）、`ws` 自动 pong 内存耗尽、`adm-zip` 解压炸弹防护可被绕过等 7 条、`body-parser` DoS、`zod` 内存耗尽。`npm audit fix`（不带 `--force`），`better-sqlite3` / `esbuild` 原生构建产物未动。

**性能（先量后改）**

10. **`GET /api/state` −60%** — 1 万条文件行时 p50 7.81 → **3.10 ms**、p95 10.90 → **4.32 ms**、p99 13.55 → **5.38 ms**，响应体逐字节不变。原先物化**全部**文件行再逐个按权限过滤；现在先算出「可访问且已解锁」的 Pad 集合，再走 `idx_files_pad_id` 只取这些 Pad 的文件（`findFilesByPadId` / `findFilesByPadIds` / `findWithoutPad`）。`fileService.clearFiles` 与 `padService.purgePadPhysically` 的同类全表扫描一并收口。
11. **基准脚本 `npm run bench`（P1）** — 新增 `bench/run.js`（零新依赖）：起真实服务进程，语料在停机时直接种入 SQLite，输入由固定种子生成。覆盖 boot / 击键（1 / 10 / 90KB）/ 快照 / 扇出 / state / 搜索。它不是测试、不进 CI（绝对数值依赖机器），用途是**同机前后对比**；写它时踩到的三个会让数字悄悄失真的坑已写进头注释。
12. **修订快照合并为单事务（P3）** — INSERT + 裁剪 + 节流账本一次提交；正文缓存里的账本在**提交之后**才同步（原先在事务内，COMMIT 失败会让缓存领先于库，下一次写入因此跳过本该补上的快照）。`maybeSnapshot` 改为尽力而为：快照失败不应让一次已提交的编辑收不到 ack。延迟无可测变化 —— 保留它为的是一致性。
13. **广播只编码一次（P4）** — 每帧 `Buffer.from(JSON.stringify(...))` 一次再发给各连接；`{ binary: false }` 不可省，否则浏览器收到的是 `Blob`。端到端测不出差别，隔离微基准下单次 90KB × 24 接收端的编码开销 0.04–0.09 → 0.002–0.019 ms。
14. **量过之后没有改的** — SQLite `cache_size` / `mmap_size` / `temp_store`（对标 SiYuan 的做法）实测无收益且常驻内存多 2–3 MB，已回退。**不换语言重写**：击键往返 p50 0.10–0.19 ms，瓶颈不在运行时；重新评估的四个可判定触发条件写在专项文档 §5.4。
15. **文档与测试基建** — 新增 `tests/integrity.test.js`（备份校验、校验脚本在容器内的暂存位置、只读降级）、`tests/helpers.js` 增 `stopServerKeepData`；`docs/DEPLOYMENT.md`（就绪探针的完整性语义、校验过的备份与退出码表、两条排障行）、`.env.example`、README、AGENTS.md 同步。另修正一条过时的 E2E 断言：界面已中文化，而 `password.spec.ts` 仍断言英文文案（来自未提交的前端改动，非本轮引入，但会让 CI 的 e2e 任务失败）。

### 修订历史 + Pad 回收站（P0 数据可恢复性改造）

> 为了什么：公网多用户部署下唯一「出事不可逆」的缺口——`pads` 表只有单行 `text`，`deletePad` 是硬删，一次误删或错误覆盖就是永久数据丢失，`backup.sh` 全库快照粒度太粗。本特性落地工程实施文档 `docs/revision-history-and-trash.md`（含内嵌 Spec §4 行为契约）：R1–R8 八组需求、新增 22 例集成测试（全量 **138/138**），既有回归零下降。

1. **修订快照（R1）** — 新增 `pad_revisions` 全量快照表（`db/revisions.ts`），写路径挂 `versionService.maybeSnapshot`：距上次快照 ≥ `REVISION_SNAPSHOT_INTERVAL_MS`（默认 5 min）**或**版本差 ≥ `REVISION_MAX_VERSION_GAP`（默认 50）即落盘，二者任一满足；建 Pad 即写首版锚点（回滚到「最开始」永远存在）；每 Pad 上限 `MAX_REVISIONS_PER_PAD`（默认 50），淘汰最旧但**首版锚点永不淘汰**；节流账本（`last_revision_at/version`）放 pads 行，热路径零额外查询，快照落盘后同步回写 bodyCache 防 throttle 早触发。
2. **修订列表 / 预览 / 回滚（R2/R3）** — `GET /revisions`（元数据 + charCount，**永不含正文**）、`GET /revisions/:rid`（单条全文预览，跨 Pad revision id 一律 404）、`POST /revisions/:rid/restore`（回滚）。回滚协议：必传 `baseVersion`（缺失 400、不符 409 且**零副作用**——不改正文不写快照），回滚前强制留存当前状态快照、回滚后再写一条（可回看可再撤销），版本走正常 `text_version + 1` 并广播 `text-update`。权限对齐设密码：`canManagePad`（owner/creator/admin），受邀成员不可自行回滚（AD6）。加锁 Pad 全链路挂 `padUnlock`。
3. **软删除 + 回收站（R4/R5）** — `DELETE /api/pads/:id` 语义改为软删（`pads.deleted_at`）：显式删 FTS 行（触发器只覆盖物理删，漏删即搜索泄露）、**保留** `pad_file_refs` 附件引用与全部快照（AD4：恢复后附件立即可用）、清 unlock token（恢复后需重新解锁）、断 WS（4404）并广播 `pad-deleted`、写删除前最终快照。新增 `/api/trash` 三端点：列表（含 `expiresAt`，仅显示可管理者）、恢复（`pad-restored` 新 WS 帧 + 全量状态广播；活跃 Pad → 409 `not-in-trash`）、彻底删除（物理删行 + 触发器清 FTS/refs + 快照级联 + 附件异步 unlink）。恢复完整性有测试钉住：正文 SHA256、`textVersion`、密码保护逐项相等。
4. **TTL 清理（R6）** — 回收站超期（`TRASH_TTL_DAYS` 默认 30 天）由**既有文件 TTL 小时级定时器顺带执行**（AD7：不新增定时器，关停顺序契约不变）；DB 清理同步、磁盘 unlink 全走 `fs.promises`；启动即跑一轮（测试用 backdate 验证）。软删期间附件不参与 TTL 回收（引用边冻结）。
5. **搜索增强（R8）** — `/api/search` 双路径混合：≥3 字符词走 FTS5 MATCH（trigram 分词下短语天然子串匹配，`"arch"` 命中 `architecture`——实测 trigram 下 FTS5 前缀语法 `"tok*"` **静默匹配空集**，实施文档 §5.9 的原方案不成立，故不引入）；1–2 字符词（典型中文双字词「架构」）trigram 无法表示，改 LIKE 扫 `pad_search`（≤ MAX_PADS 全扫，代价可忽略），混合查询对 MATCH 候选做 LIKE 后过滤，多词 AND 语义跨路径保留；纯数字 `q` 命中可访问 Pad 时首位直达（`kind:'pad-id'`）。两条路径共用同一逐结果权限链（`canAccessPad` + unlock token 门禁）与 U+E000/E001 snippet 管道（LIKE 路径手工构造同格式 snippet）。
6. **hash 路由（R7）** — 新增 `public/js/router.js`（纯前端零依赖）：`#/pad/<id>` 刷新直达、切 Pad 推历史记录、浏览器前进/后退跨 Pad 导航、`#/trash` 直开回收站、非法 hash 静默回退并清栈；无 hash 旧链接行为不变（AD11：URL 是唯一事实源，不写 localStorage）。循环安全靠 `switchPad` 幂等早退 + 同值 hash 赋值不触发 `hashchange`，无需 suppress 标志。
7. **前端** — `history.js`（修订列表/快照预览/回滚 + 回收站列表/恢复/彻底删除，按需拉取不进全局 state）、Pad 标签右键/长按菜单改双项（历史版本 / 移到回收站）、移除「最后一个 Pad 不可删」纯客户端硬阻断（与服务端语义对齐）、回滚成功后 drop 该 Pad 本地同步状态再重拉（防止 pending patch 在新基线上重放已回滚内容）、`pad-restored` 到端处理、搜索结果支持 pad-id 直达标记。顺手修两个弹窗层真实缺陷：`modal-manager` 按栈深动态 z-index（此前后定义的弹窗永远盖住先开的确认弹窗，堆叠确认不可点）；新增 `.revision-preview[hidden]` 覆盖（作者 `display:flex` 压过 UA `[hidden]`）。
8. **门控与配置** — 新增 3 条 HTTP 写路径全部过 `requireWriteAccess`，gated 清单测试 11 → **14 HTTP**（+1 WS 不变 = 15）；`tests/write-access.test.js` 无 grant 调用回滚/恢复/彻底删除均 403 `WRITE_REQUIRED`。新增环境变量 `TRASH_TTL_DAYS` / `REVISION_SNAPSHOT_INTERVAL_MS` / `REVISION_MAX_VERSION_GAP` / `MAX_REVISIONS_PER_PAD`（`src/config.ts` 统一解析，`.env.example` + README 同步）。

### 修复

- **CI 测试矩阵 Node 18 腿失败 → 支持地板提升到 Node 20.16+** — 两层原因叠加：① `npm test` 的 `node --import tsx` 中 `--import` 是 Node 20.6+ 专属 flag（已移除，测试文件与 harness 均为纯 JS，被测服务由 harness 显式经 tsx CLI 启动）；② 移除后本机以官方 Node 18.20.8 复现仍失败 19 例，全部为 `pdf-parse@2.4.5` 模块加载即 `DOMMatrix is not defined`——该依赖**官方声明 `engines: node >=20.16.0 <21 || >=22.3.0`**，捆绑的 pdfjs 仅在新版 Node 注入浏览器全局。上游明确不支持 18，不做脆弱的 polyfill 硬扛。处置：`engines` 收紧为 `>=20.16.0`，CI 矩阵 `[18, 20, 22]` → `[20, 22]`，README badge 同步；与 Docker 镜像 `node:20-alpine`（20.19）一致。Node 18 属 EOL（2025-04），此为声明与现实对齐而非能力回退。

## [1.3.0] - 2026-09-06

### UI 视觉重构 + 断线/远端编辑交互完善

> 为了什么：上线公网前的整体观感与可感知性升级——协作工具的价值一半在"确信对方在动"，一半在断线时不让人干等。MINOR 版本：新增用户可见功能（断线横幅/重连倒计时、远端编辑提示），无破坏性变更。

1. **视觉系统（设计令牌全量收紧）** — 圆角 12/18px → 8/12px + pill；三层阴影统一为单一柔和扩散阴影；文字层级改 rgba 透明度体系并新增 tertiary 层；新增 `--link` 色板；暗色主色对齐 `#2997ff`。排版：正文 17px + 收紧字距，SF Pro Text/Display 按职责分工。所有交互元素统一 `:focus-visible` 蓝色焦点环（可访问性）。
2. **断线可感知（新增）** — WS 断线由纯状态点改为横幅 + 重连倒计时 + 「立即重连」按钮（`startReconnectCountdown` / `reconnectNow`），用户从"不知道断了"变成"知道几秒后回来"。
3. **远端编辑提示（新增）** — `text-sync` 新增 remote-hint：远端改动落进编辑器时给出可感知提示（旧代码审查 M3「远端有更新可感知性」落地）。
4. **弹窗管理收口** — 新增 `modal-manager.js`，弹窗关闭逻辑集中单模块；`shortcuts.js` 相应瘦身。
5. **验证** — 116/116 集成 + 17/17 e2e（真实浏览器）；桌面 1280px / 移动 375px 双断点截图核对。移动端隐藏状态点、第二用户对私有 Pad 403 均为既有设计行为。

## [1.2.5] - 2026-09-06

> 公网上线前的最后一轮清欠。为了什么：PRR 评估给出的两项上线阻断项——CI 主分支因 e2e 失败而常红（失去发布门禁与信任信号）、备份/恢复从未验证过（公网即真实用户数据，恢复没演练过等于没有备份）——全部清零；过程中顺带修掉一个 Pad #1 弃用遗留的真实用户 bug，并补上法律上一直缺失的开源授权文件。公网部署的工程前提至此齐备。

### 开源合规：MIT 许可证落地

1. **`LICENSE` 文件（MIT 全文）** — 为了什么：此前 README 写 "MIT"、`package.json.license` 也是 "MIT"，但仓库内无许可证文件，法律上不构成有效授权（开源成熟度对标的 P0 硬阻断，任何评估自托管方案的团队第一眼看的就是它）。补入标准 MIT 全文，版权行 `Copyright (c) 2026 ZMT-ZGX`。
2. **README License 章节升级 + 顶部 badge** — License 章节改为链接到 LICENSE 文件并标注版权人；顶部新增 CI / License / Node >=18 / Release（GitHub tag）四个真实状态 badge，仓库列表页获得信任信号。

### 公网上线阻断项清欠：e2e 修复 + 备份恢复演练

1. **e2e 套件修复（17/17，修复 CI 红灯）** — 两个叠加的根因：
   - **真实用户 bug：零 Pad 安装永远显示离线** — 为了什么：Pad #1 播种移除后，全新实例没有任何 Pad，客户端 `connectWS()` 以默认 `padId=1` 连接，服务端按访问控制语义 `4404 Pad not found` 关闭（`src/ws/index.ts`），状态停留在「重连中」——每个新装用户开局即见假离线。修复：`app.js` init 仅当当前 Pad 存在于 Pad 列表时才连接，零 Pad 时刻意保持离线——`switchPad()` 在第一个 Pad 创建的瞬间即建立连接（该函数本就调用 `connectWS()`），同步能力无缺口，消除的只是误导性的离线状态与 4404 toast。
   - **e2e 滞后于已发布 UI** — `basic.spec` 断言旧版英文文案（`chars`/`line`），字数统计 v1.2.0 已重做为「N 字 · N 行」；断言更新为当前格式。`global-setup` 适配零 Pad 拓扑：镜像真实首用流程（自动注册 → 建 Pad → 重载 → 在线），此前它期望零 Pad 服务器直接在线，Pad #1 弃用后必然超时（预存失败，与代码改动无关，已用 stash 基线实验证明）。
2. **备份恢复演练 + `scripts/restore.sh`** — 为了什么：S9「备份恢复演练」——公网部署意味着真实用户数据，`backup.sh` 存在但恢复从未被验证，等于没有备份。完整执行备份 → 清空数据卷 → 恢复 → 启动验证（活体快照，服务器运行中取）。验证 4 项全过：快照事务一致性（快照后的写入未泄漏进恢复结果）、附件字节与库内 `files.size` 精确一致、FTS 启动自动重建、健康探针 200。新增 `scripts/restore.sh`（与 `backup.sh` 对称：停机 → 恢复库 → 清理 `-wal/-shm` → 恢复 files → 重启），DEPLOYMENT.md §5 补演练记录。演练中发现并规避的坑已写进脚本注释：快照先落在数据卷 `data/backups/`，**必须先拷出宿主机再对卷做破坏性操作**。cron 定时与异地拷贝属运营侧配置，不在脚本范围。

## [1.2.4] - 2026-09-06

### 热路径收尾 + 前端资产自托管（2026-09-06）

1. **WS patch 路径不再每击键重读全文（per-pad 正文缓存）** — `applyPatch` 每次都要从 SQLite `SELECT *` 整行物化最多 100KB 正文当 patch 基底，但该基底必然等于上一笔 `updatePadText` 写入的正文。新增 `db/pads.ts` 进程内 per-pad 正文缓存（Pad 上限 `MAX_PADS=50`，界约 5MB；`updateText` 写入即刷新、`updatePassword`/`remove` 失效；调用方恒收到浅拷贝、不与缓存条目共享可变对象）。SQLite 行仍是唯一真相源——SIGKILL 后新进程首次读即重建，与"只允许索引滞后"的既有契约一致。回归测试：HTTP 写入 ↔ WS patch 双向交错后 patch 基底必须与已提交正文一致。
2. **`prepareCached` 语句缓存（`sqlite.ts`）** — `db.prepare()` 每次调用都重新编译 SQL，对每击键/每请求级语句是纯开销（search snippet 此前已单独享受过该待遇）。统一提供 per-handle 的编译缓存，套用到热语句：`pads.findById/findByIdMeta/findAllMeta/count/updateText/updatePassword/remove`、`users.exists/findByCode`（auth 中间件每请求）、`files.findById`（每文件访问检查）、`writeGrants.findByUser/touch`（gated 模式每击键）。调用方必须在函数体内懒调用（`getDb()` 在 open 前为 null）。
3. **HTTP 全文 PUT 的版本检查降级为 meta 读** — `padService.updateText` 原先为比较一个整数整行读出正文；改走 `findPadMetaById`，仅 409 冲突路径（客户端需要权威正文做合并）才回读全文。
4. **前端 CDN 依赖清零（全部自托管）** — marked / DOMPurify / hotkeys-js / AlloyFinger 从 jsdelivr 移入 `public/vendor/`（与既有 `diff_match_patch.js` 同模式）。文件与原先 SRI 固定的 jsdelivr 版本**逐字节一致**（下载后 sha384 与原 `integrity` 属性逐一核对）。LAN-first 工具在断网环境下不再丢失预览/净化/快捷键/手势；CSP `script-src` 相应收紧为 `'self'`，被入侵的 CDN 无法再向页面注入脚本。回归测试：页面 HTML 不得再含 CDN 引用、5 个 vendor 资产必须本地可服务、`script-src 'self'` header 断言。
5. **padFileRefs 批量 flush 的 id 长度查询提升到整批一次** — 原 `refresh()` 每个 Pad 查一次 `SELECT DISTINCT LENGTH(id)`，同一 flush 批内重复；现由调用方（节流 flush / 启动重建）算一次传入。

### 安全遗留清欠（2026-09-06）

> 上一轮评审的「已知问题（如实记录，未修）」与旧 code-review 报告的遗留项清欠。经逐项核实：存储配额竞态（①）实际已由 v1.2.3 的 `storageQuota` 预留账本修复，原注记未同步；本轮实际落地 ②、S9「公开 Pad #1 收纳」与旧审查 M1 三项。

1. **TTL 引用检查改走 `pad_file_refs` junction 表（原已知问题 ②）** — 小时级 TTL 清理原先对**每个**过期候选执行一次 `instr(p.text, 'files/' || files.id)` 全扫全部 Pad 正文（O(过期数 × Pad 数 × 正文体积)，全部在事件循环上同步执行），Pad 与文件积累后单次清理可拖慢事件循环数秒。新增 `pad_file_refs(pad_id, file_id)` 连接表（`db/padFileRefs.ts`）：随 FTS 同一道**节流 flush** 刷新（同一事务、同一 retry-then-drop 契约）、启动时随 `reconcileSearchIndex()` 一并重建、Pad 删除经 `pad_frd` 触发器清边。TTL 扫描改为索引查询前先同步排空待刷新队列（`flushSearchSyncNow`），确保引用边不落后于刚写入的正文——防抖窗口内新加的引用依然保护文件。**裸 `files/<id>` 子串匹配语义逐字保留**（含「短 id 命中长 token 也算被引用」的安全方向），提取侧按现有文件 id 长度集合解析前缀候选，与原 `instr` 行为等价。
2. **旧库公开 Pad 启动告警（部署计划 S9「公开 Pad #1 收纳」）** — 新部署已不再播种 Pad #1，但旧库若仍带有 `owner_user_id=NULL` 的公开 Pad，公网部署下任何注册用户都可读、且可管理无主上传。生产模式（`NODE_ENV=production`）启动时检测并告警，列出 Pad id 与处置选项（admin API 删除 / 设口令锁定）；不做静默迁移——内容是运营者的数据，去留由人决定。
3. **CSP `connect-src` 收紧为 `'self'`（旧 code-review M1）** — 原先 `["'self'", 'ws:', 'wss:']` 里的裸 `ws:`/`wss:` 允许向**任意主机**发起 socket 连接；客户端唯一会连的就是同源 WS（CSP3 下 `'self'` 本就覆盖同源 ws/wss），WS 握手另有 Origin 校验。纯纵深防御收紧。
4. **文档更正** — v1.2.3 评审记录里的「已知问题 ①（存储配额 check-then-act 竞态）」实际已由同版本落地的 `storageQuota` 预留账本修复（upload 与 convert 两条写路径都在同一同步块内预留字节，并发请求互相可见），原「未修」注记予以更正；`docs/public-deployment-plan.md` S9 表两项标记完成。
5. **回归测试** — 新增 3 例（全量 **114/114**）：junction 随运行时编辑记录/清除引用边、跨 Pad 引用经 `pad_frd` 触发器随 Pad 删除清边、重启后 TTL 扫描保护运行时写入的引用并回收无主过期文件、`connect-src 'self'` header 断言。

### 健壮性与每请求开销修复（代码级审查落地）

1. **优雅关停顺序修复（正确性）** — 原先 `store.flushSync()`（其内部是 `sqlite.close()`，会把 DB 句柄置 null）在排空请求**之前**执行：SIGTERM 后最长 5 秒的排空窗口内，任何在途请求再碰数据库都会得到 `null.prepare` TypeError → 500。现在 SQLite 只在 `server.close()` 排空回调内关闭，FTS flush 仍在关库前（库还开着时）执行；排空时补 `closeIdleConnections()`，keep-alive 空闲连接不再把 `server.close()` 拖到 5 秒硬超时。
2. **进程级异常兜底** — 新增 `unhandledRejection`（记录、不退出：TTL 清理这类异步旁路任务的失败不应拖垮整个实例）与 `uncaughtException`（走同一套排空流程、以非零码退出）处理器。文件 TTL 定时任务补上 `.catch`——此前一次 `SQLITE_BUSY`/IO 错误就会以 unhandled rejection 杀死进程（Node ≥15 默认行为）。
3. **转换 worker 内存峰值 ≈5× → 1×** — `convert-worker.js` 里九处 `Buffer.from(buffer)`（PDF/XLSX/DOCX/PPTX/图片路径、zip 预检、文本解码）都在结构化克隆副本之外又堆上第二份全量拷贝，100MB 输入峰值内存约 500MB，直接顶穿 worker 堆上限导致大文件转换必然 OOM。全部改为按引用使用（`buffer` 本身是只读的克隆副本；PDF 路径用 `Uint8Array` 视图替代拷贝），峰值回落到克隆本身。
4. **gated 模式每击键 2 次 `write_grants` 查询 → 1 次** — `requireWriteAccess`（HTTP）与 WS patch 复检原先各自执行 `status()` + `renewIfNeeded()`，两次 SELECT 查同一行。滑动续期改为 `renewFromStatus(userId, status)`，直接复用刚算出的 status，不再回库。
5. **锁定 Pad 的请求不再为读一个布尔值拖出全文** — `requirePadUnlock` 原先走 `findById`（`SELECT *`，含最多 100KB 正文）只为检查 `pad.password`。新增 `padService.getPadMetaById`（`findByIdMeta`），并且 **meta 查询补上 `text_version` 列**——此前 `rowToPadMeta` 返回恒为 0 的 `textVersion`（类型上是完整 `Pad`，实则靠约定防雷），现在 meta 行可以如实回答"这个 Pad 在第几版"，条件更新检查不再依赖全文行。
6. **静态资源不再过会话鉴权** — `express.static` 移到 body parser 与 `authenticate` 之前：此前页面加载的每个 JS/CSS/图片请求都要付 cookie 解析 + HMAC 校验 + `users` 表查询。同时删除挂在 `/vendor` 的冗余静态挂载（`public/` 已包含 `public/vendor`）。
7. **SQLite `synchronous=NORMAL`（WAL 标准搭配）** — 此前每击键提交都 FULL fsync；NORMAL 下掉电最多丢最近提交、不会损坏库。
8. **杂项** — 文件 TTL 清理的兜底 Pad 查找改用 `findAllMeta()`（原先 `findAll()` 会把全部 Pad 正文拉进内存），无 Pad 可广播时静默跳过；启动日志的 Pad 计数改用 `count()`。
9. **回归测试** — `tests/concurrency.test.js` 新增「同一 `operationId` 重试必须按重复处理而非 nack」用例（ACK 丢失重发场景：去重表必须在版本检查前短路，重复投递不得再次推进版本）。

## [1.2.3] - 2026-09-05

### 同步协议瘦身 + FTS 节流 + 文件生命周期修复（竞品代码级分析落地）

> 依据：`docs/competitive-analysis-code-level.md`（HedgeDoc / Etherpad / Yjs / ShareDB / Docmost / Memos / SilverBullet 源码对比）。Etherpad `PadMessageHandler.ts` 的 `ACCEPT_COMMIT`（ack 只回版本号）与 HedgeDoc `realtime-note.service.ts` 的「定时快照代替每键写库」是本次改造的两个主要参照。

1. **patch-ack 与 patch 广播帧去全量正文（P0，带宽/序列化 CPU）** — 服务端 `applyPatch` 本就要求客户端携带 `baseVersion` 且与 `pad.textVersion` 一致才应用，因此 ack 时刻服务端正文**必然**等于发送方已持有的 `sentText`，回传全文是零信息的双份序列化。现在 `patch-ack` 只回 `{textVersion, seq}`；广播帧同样只含 diff，接收方对本地 shadow `patch_apply` 重建正文（此前每击键向每个其他客户端多推一份最多 100KB 的正文），失败时沿用 HTTP `loadPadContent()` 重同步。`ackInflight` 相应简化（shadow 直接推进到 `sentText`，DOM 写路径删除）。
2. **IME 组合态兼容 diff-only 广播** — `applyRemotePatch` 原先只在「携带权威正文」分支有 IME 暂存；正文取消后补丁帧改为 park 成 `pendingRemotePatch`（core.js per-pad 状态新增字段），`compositionend` 时先于 `pendingRemoteState` 回放，继续保证组合态不写 `textarea.value`。
3. **FTS 索引从「每击键全量重建」改为按 Pad 节流刷新（P0，写放大）** — 删除 `pad_au` UPDATE 触发器（`DROP TRIGGER IF EXISTS`，老库幂等迁移），`db/pads.ts` 新增 per-pad 防抖（`FTS_SYNC_DEBOUNCE_MS`，默认 1200ms）：窗口内多次编辑只保留最新正文，窗口结束时一个事务批量 `UPDATE pad_search`。**正文行仍同步落盘**（崩溃丢数据窗口不变，测试以 SIGKILL 清场故不做落库 debounce），仅 trigram 重分词延迟；启动时 `reconcileSearchIndex()` 从 `pads` 表全量对账，停机时 `flushSearchSyncNow()` 收尾。搜索一致性窗口 ≤ 1.2s，已记入文档。
4. **文件 TTL 回收加引用保护（P0，数据安全）** — `findExpired` 增加反连接子查询：正文含 `files/<id>` 引用的附件**永不过期**（删除被正文引用的文件会留下永久破图/死链）。TTL 语义变为「未被任何 Pad 正文引用且超过 `FILE_TTL_HOURS`」。`deletePad` / `deleteFile` / `clearFiles` / 转换替换源文件 / TTL 批清理全部改为 `fs.promises.unlink`（并发），`cleanupExpiredFiles` 转 async。
5. **上传原子化** — 上传先写 `.part` 临时文件，流结束后 `rename` 到最终名；并发读侧要么看到完整文件要么看不到，不再可能读到半截正文。失败/中止路径清理临时文件（fire-and-forget async unlink）。
6. **在线成员 presence（P1，协作可感知性）** — 新增 `{type:'presence'}` / `{type:'presence-request'}` WS 消息：客户端在输入/空闲翻转时广播 `{name, active}`（500ms 节流），服务端**只转发不存储**（400ms/连接节流防刷），新连接加入时全房间（含新连接）应答一轮实现秒级收敛；断开时服务端广播 `gone`，客户端另有 35s 陈旧度兜底清理。UI 为头部彩色芯片（颜色由 wsId 哈希得出），active 成员呼吸闪烁；移动端隐藏。刻意**不做 textarea 远端光标叠加**（原生 textarea 无法承载 caret overlay，属独立专题）。
7. **测试** — 新增 5 例：陈旧 baseVersion 拒收并回传权威正文、匹配 baseVersion 接受且 ack 无正文、presence 转发/回显排除/离场广播、FTS 节流前后搜索可见性、TTL 回收保留被引用文件且异步删除磁盘文件；原「广播帧必须携带正文」断言反转为「必须 diff-only」。当时全量 91/91；最终全量见下方「并发协议收紧」（102/102）。
8. **环境变量** — 新增 `FTS_SYNC_DEBOUNCE_MS`（默认 1200）；`FILE_TTL_HOURS` 语义更新（仅回收未被引用文件），`.env.example` / README 同步。

### 并发协议收紧：并发控制由 opt-in 改为强制（P0，2026-09-04）

1. **`baseVersion` 改为强制（P0，正确性）** — `padService.applyPatch` 与 `updateText` 原先在 `baseVersion` 缺失时**整段跳过版本校验**，使乐观并发控制形同 opt-in：任何客户端只要省略这个字段，就能把基于旧版本的 patch / 整篇正文直接套用到服务端当前状态上，静默覆盖并发编辑。现在缺失即拒绝（WS 返回 `patch-nack`，HTTP 返回 `409 conflict` 走客户端既有的重同步合并路径）。自带客户端本就每次都发送 `baseVersion`，因此正常协作路径不受影响。

   > **行为变更**：直接调用 API 的外部脚本/旧客户端必须为写请求带上 `baseVersion`，否则会被 `409` 拒绝。这是收紧协议换取正确性的必要代价。

2. **WS 握手改为 fail-closed（P1，安全）** — `isAllowedOrigin()` 对**缺失** `Origin` 头返回 `true`（fail-open），而 WS 鉴权路径直接复用该函数且没有 Referer 兜底，导致任何不带 `Origin` 的 WS 客户端都能进入 pad 房间。浏览器在 WS 握手时总是发送 `Origin`，因此默认改为拒绝；非浏览器/脚本客户端需显式 `WS_ALLOW_NO_ORIGIN=true` 才放行。

3. **回归测试** — 新增 `tests/concurrency.test.js`（4 例）：省略 `baseVersion` 的 patch 必须被 nack 且不覆盖并发编辑、省略 `baseVersion` 的整篇写入必须 409、无 `Origin` 的 WS 必须被 4400 拒绝、opt-in 时脚本客户端仍可连接。原「并发 patch 两个都成功」的用例改写为「同 base 的两个 patch 只有一个生效、另一个 nack」——它此前正是依赖被跳过的版本校验才成立。全量 **102/102** 通过。

### 安全专项修复（S1–S8，2026-09-03）

> 覆盖：依赖漏洞 / 后端权限 / 前端 XSS / 文件上传与转换 / WebSocket / 数据库与配置脱敏。完整审计后修复 8 项，新增回归测试 `tests/security.test.js`。`npm audit` 复核：**0 漏洞**（含把 `dompurify` 固定到已修复 mXSS 的版本）。

1. **WS 原型链污染崩溃（P0，S1）** — `src/ws/index.ts` 在 `safeParse` 之外、直接 `Object.assign` 客户端帧前，恶意 `{type:"constructor", ...}` 会触碰 `Object.prototype`，引发同步 `TypeError` 杀进程。改为对所有 `message.data` 先做 `try/catch JSON.parse` + 结构守卫，`type` 必须是枚举白名单字符串才进入分发；非法帧仅记录并丢弃，不再抛出。
2. **WS 过长 close reason RangeError 崩溃（P0，S2）** — 早期 `try/finally` 中对 `ws.close(...)` 传入超长 `reason` 会抛同步 `RangeError`（非法长度），该异常逃出 `handleClose` 顶层。改为 `safeClose()` 封装（`src/ws/close.ts`）：对 `reason` 截断到 123 字节并 `try/catch`，连接准入 / auth 握手 / 消息分发 / 写门控 / 优雅关闭等**全部**关闭路径统一走它；帧拒绝路径（`rejectFrame`）保留「细节进日志、客户端只收固定短 reason」的语义并复用 `safeClose`。
3. **上传 rename 后孤儿文件 + 字段顺序绕过（P1，S3）** — `fileService.uploadFile` 先前先 `rename` 落盘再校验权限/配额，被拒的上传会留下无法回收的磁盘孤儿文件；且校验依赖请求字段顺序，畸形体可绕过早期检查。`convert-worker.js` 与 `fileService` 改为**先鉴权、先配额、先写 `.part` 临时文件，`rename` 成功后才计入库**；所有失败/中止路径清理 `.part`（fire-and-forget `fs.promises.unlink`）。
4. **padService 空守卫（P1）** — `padService.getPad` / `getState` / `applyPatch` 在 `pad` 为 `null` 时补 `ForbiddenError`/`BadRequest` 守卫，避免空值向下透传导致 500 或误读。
5. **XLSX 解压炸弹 OOM（P1，S4）** — 转换路径按中央目录声明的 `uncompressedSize` 直接 `Buffer.alloc` 解压，恶意 zip 可瞬间分配数 GB 致 OOM。`convert-worker.js` 改为**两层防御**（上限复用 `CONVERT_MAX_BYTES`，经 `workerData.maxBytes` 注入）：① 中央目录**声明预检**——per-entry / 总量上限 + 压缩比率检查（`getEntries()` 只解析中央目录，不解压，检查本身不可攻击）；② **实际流式解压验证**——每个 entry 经 zlib 流式管道解压，累计输出超过上限立即中止，chunks 只计数不物化。声明尺寸撒谎时，真实输出一旦越过上限即被捕获，解析库随后的解压不可能超过已测得的真实尺寸。代价：OOXML 解压两遍（验证 + 解析），在 60s 超时的 worker 内可接受。
6. **嵌套 worker 僵尸（P1，S5）** — 转换超时后 `worker.terminate()` 未 `await`，且孙 worker（`worker-f`，read-excel-file 内部解析线程）未设 `resourceLimits`，超时后成为无父引用僵尸。`convertService` 改为 `await terminate()` 并给**外层** worker 设 `resourceLimits`。孙 worker 本进程无句柄、`resourceLimits` **无法**注入——其内存改由 `assertSafeArchive` 的流式解压验证兜底（真实解压总量限制在 `CONVERT_MAX_BYTES` 内，见 S4），外加转换并发上限。
7. **预览 XSS + DOMPurify 版本（P1，S6）** — `DOMPurify@3.0.11` 存在嵌套属性 mXSS CVE；且 `public/js/preview.js` 因模块导入路径写错**从未被加载**，预览实际退回未净化的 `innerHTML`。修正导入、固定 `dompurify` 到已修复版本、并在 `innerHTML` 前强制 `DOMPurify.sanitize`，无净化器时回落为 `escapeHtml` 纯文本。
8. **加锁 Pad 离线队列明文落盘（P1，S7）** — 离线队列以明文 `localStorage` 写入加锁 Pad 正文；队列首条是「已确认 shadow → 最新正文」的 diff，对刚加载的 Pad 而言**等同于整篇文档**，等于把受口令保护的内容以明文留在磁盘（同源任意脚本可读、且跨浏览器重启留存）。改为**加锁 Pad 的队列只存内存、绝不持久化**：`core.js` 新增 `volatilePatchQueue`，`getPatchQueue`/`setPatchQueue` 对 `isPadLocked()` 的 Pad 只走内存分支，并在 Pad 变为已知加锁态时 `localStorage.removeItem` 清除此前遗留的明文。

   > **取舍**：这是「不落盘」而非「加密落盘」——加锁 Pad 的待发离线编辑在页面重载后会丢失（加密方案可实现恢复，代价是引入客户端密钥派生与口令耦合的攻击面）。**未加锁 Pad 的队列行为不变**，仍写 `localStorage` 且配额超限时降级保留最新一条。

**权限层（S8）** — 公开 Pad 上任意自注册用户此前可删除/清空他人文件（`DELETE /api/files/:id`、`clearFiles` 仅 `checkOrigin` 未校验归属）。`routes/files.ts` 改为 `requireWriteAccess` + `requirePadUnlock` 双门控，且删除/清空经 `fileService` 内 `canAccessPad(req.userId, pad)` 复检；`security.test.js` 新增「跨用户删除被 403 拒绝」用例。

**回归测试** — 新增 `tests/security.test.js`（**7 例**全绿：恶意 WS 帧不崩溃、被拒上传不留孤儿文件、跨用户删文件被拒、压缩炸弹被拒且进程存活、聚合/按账户存储配额各 1、注册限流；后三项属 9.3/9.4 回归，随安全专项一并落地）；`tests/identity.test.js` / `tests/smoke.test.js` 同步加固权限与 WS 健壮性断言。

### 范围外新增（本轮一并落地，原规格未要求）

1. **聚合存储配额** — 新增 `MAX_STORAGE_BYTES`（实例总上限，默认 2GB）与 `MAX_STORAGE_BYTES_PER_USER`（按账户上限，默认 512MB）。per-file 上限只约束单次上传，此前一个账户可反复传 100MB 直至磁盘写满。配额在 `rename` 前检查（被拒上传不留盘），`db/files.sumBytes` 支持 per-owner 聚合。
2. **presence join 节流上限** — 新连接清除房间 400ms 转发节流的操作，按 Pad 加 2s（`PRESENCE_RESET_COOLDOWN_MS`）冷却：否则一个循环重连的客户端让每个在线者在每次加入时重广播，单 socket 产生 O(N²) 帧。代价：极端场景下新加入者的收敛最迟 ~2s（仍为秒级，但低于此前「立即」）。
3. **日志脱敏补全** — pino `redact` 增加 `passphrase` / `adminToken` 键。
4. **invitations 表迁移** — 删除用户时联动清理授权（外键 CASCADE），替代手工 DELETE。
5. **store/index.ts 重构** — factory 函数改 class 形态（对齐 services 的类风格），行为不变。
6. **测试 harness 去重** — 新增 `tests/helpers.js`（`installOriginFetch` / `getPristineFetch` / `spawnServer` / `stopServer`），消除 5 个测试文件各自的复制粘贴 spawn/stop 块；smoke 保留自己的 per-request Origin 注入（其部分用例断言「无 Origin 请求被拒」）。
7. **写权限 UI 补齐** — header 新增可写态 chip（显示剩余天数 + 「放弃写权限」按钮，修复释放操作在 UI 上不可达），只读横幅同步补 `[hidden]` 显式覆盖（author `display: flex` 会压过 UA 的 `hidden` 规则，横幅此前永不可隐藏）。
8. **文档** — `docs/competitive-analysis.md`（竞品五维横评）、`docs/oss-gap-analysis.md`、`docs/public-deployment-plan.md`（公网团队部署清单）。

### 评审落地：转换破坏性写语义 + 转换配额（2026-09-04）

> 二次对抗审查发现转换路径的两个真实缺口，与 S8（跨用户删除）同源。

1. **转换属破坏性写，非读（权限缺口）** — `convertService.convert` 此前只做 `canAccessFile`（读级）检查，但转换成功后 `removeFile` + `unlink` **删除源文件**：持写权限用户可把他人上传转换掉，绕过 `deleteFile` 的 `canManagePad` 门控。现增加破坏性写门控：Pad 管理者（owner/admin）恒可；上传者本人可（转换自己的上传）；无主 legacy 上传同 `deleteFile` 放宽（登录即可）；匿名 403。回归测试：`security.test.js` 新增「跨用户转换被 403 拒绝且源文件原样存活」（当时全量 103/103，最终全量见下方 markitdown 同步条目）。
2. **转换配额旁路** — 转换产物是新 `files` 行（≤50MB 输出上限），此前**不经过**实例/按账户配额：反复转换可绕过 `MAX_STORAGE_BYTES`。现于**磁盘写入前**复检实例 + 按账户配额（复用上传语义，`resolveFileOwner` 归属），超限 413 `STORAGE_QUOTA`；被拒转换不留孤儿 md、不改源文件。

> **已知问题（本节如实记录；后续处置见「安全遗留清欠 2026-09-06」）**：① 存储配额 check-then-act 竞态——`sumFileBytes` → `await rename` → `createFile` 间让出事件循环，两个并发上传可双双通过配额检查（**已修**：v1.2.3 同版落地的 `storageQuota` 预留账本在检查所在同步块内预留字节，并发上传/转换互相可见，本条原注记漏记了该修复）；② `findExpired` 对每个过期候选做 `pads.text` 全扫（50 Pad × 100KB ≈ 5MB/候选，每小时同步执行，数据增长后可拖慢事件循环数秒；**已修**：`pad_file_refs` junction 表，见「安全遗留清欠 2026-09-06」）；③ gated 模式下管理员经 WS 无法编辑——浏览器无法在 WS 握手携带 `X-Admin-Token`，管理员需兑换口令写权限（fail-closed，故无安全缺口；属有意保留的限制）。

### 转换器同步：markitdown v0.1.6 → v0.1.8b1（CSV 修复落地，2026-09-04）

> 上游参照：microsoft/markitdown（本项目的转换能力源出其 markitdown-ts 集成，后被手写 worker 取代，语义以 MarkItDown 为基准）。v0.1.8b1（预发布，2026-09-04）含 37 项修复、无新特性；v0.1.7（2026-07-29）5 项。逐项对照本项目的转换器形态后，仅 CSV 语义存在可移植差距，已同步：

1. **CSV UTF-8 BOM 剥离（markitdown#2303）** — Excel 等工具导出 CSV 时前置 BOM，原实现会把 `\uFEFF` 落进表头第一格。现于解析前剥离。
2. **CSV 空白行语义对齐（markitdown#2303）** — 原实现「丢弃全部空行」；对齐为 markitdown 语义：**外层**空行（首/尾）与**表头后紧跟**的空行删除，**中间**空行保留渲染为空表格行（`|  |  |`，可能是数据的一部分）；全空输入返回空 markdown（触发既有的「Conversion returned empty result」拒绝路径）。`rowsToMarkdownTable` 加 `keepBlankRows` 选项，XLSX / PPTX 路径保持原过滤行为不变。
3. **已核对、无需同步的上游修复** — CSV 值转义管道/换行（#2266，`escapeTableCell` 原有）；DOCX 下划线/样式容错/ZIP 大小写（#2017/#2190/#2016，mammoth 1.12 ≥ CVE-2025-11849 修复版 1.11，内部处理）；XLSX showZeroes（#2064，read-excel-file 库内部，依赖已最新）；PPTX None text/chart 容错（#2059/#2194，手写提取器天然无 None 概念，空标题已有 Slide N 兜底）；URI scheme 大小写（#2121，`toLowerCase` 判断 + `/i` 兜底正则原有）；大文件字符集（#2360，本项目恒 UTF-8 `TextDecoder`）；epub/rss/youtube/ipynb/OCR 等 — 本项目不支持这些格式，非本次差距。`npm outdated` 复核：转换相关依赖（mammoth/pdf-parse/read-excel-file/turndown/adm-zip）均无更新可用。
4. **回归测试** — `convert.test.js` 新增 5 例（20/20 全绿，全量 **108/108**）：BOM 表头剥离、前导空行不毁表、尾随空行跳过、表头后空行跳过且中间空行保留为空行格、全空输入报空结果；用例逐条对应 markitdown 上游 `test_csv_*` 断言。

### 公网团队部署：写权限门控 + 字数统计 + Pad #1 弃用（2026-09-02）

1. **写权限门控（`WRITE_ACCESS_MODE=gated`）** — 公网部署下访客默认只读，持写权限才可编辑。四层模型：访客（读）/ 持令写（口令兑换，7 天滑动续期）/ 信任成员（管理员授予，永久可撤销）/ 管理员（`X-Admin-Token`）。**信任成员白名单替代了「永久后门口令」**：同样免再输口令，但按人可撤销、可审计、无共享密钥永久泄露风险。门控覆盖全部 **12 条写路径（11 条 HTTP + WS patch）**：pads 5（PUT/POST text、create、password、delete）、files 2（delete、clear）、upload、convert、invitations 2。WS 每次 patch 复检，失效发 `{type:'write-denied'}` 并以关闭码 **4405** 关闭。口令常量时间比对（复用 `timingSafeEqual`），生产环境启动自检在 `open` 模式下告警。
2. **Pad #1 弃用** — 全新部署不再播种公开 Pad #1（其 `owner_user_id=NULL` 在公网下对任何注册者可见）。`seedDefaultPad` 移除，零 Pad 启动；新建 Pad 默认私有（归属创建者）。`deletePad` 的「不能删最后一个 Pad」保护同步放宽。
3. **昵称** — `users` 表新增 `display_name`；`PATCH /api/auth/me` 设置；成员列表与（后续）在线成员展示用昵称区分成员。
4. **成员管理 API** — `GET /api/members`、`POST /api/members/:code/write`、`DELETE /api/members/:code/write`（`X-Admin-Token`）；`GET/POST/DELETE /api/write-access/{status,redeem,release}`。
5. **字数统计重做（参考 Memos / SiYuan）** — 字数 = CJK 字符数 + 英文单词数；阅读时间按中文 400 字/分、英文 200 词/分分别加权；选区统计「选中 N 字 / 共 M 字」；中文文案 + 千分位；输入事件防抖 200ms 避免每次击键全量正则扫描。
6. **回归测试** — 新增 `tests/write-access.test.js`（9 例：open 不误拦、gated 12 条 HTTP 全 403、WS 4405、口令兑换、admin 授予/撤销、主动释放、成员列表鉴权、只读路径开放、昵称）。测试启动器适配零 Pad：`startServer` 按需 bootstrap 公开 Pad，且 `gated` 场景经 admin token 创建。

## [1.2.0] - 2026-09-01

### 协作手感与带宽 / 内存开销修复

1. **远端编辑不再把光标弹到文末** — `text-sync.js` 此前在应用远端权威正文时只 `ta.value = text`，浏览器会把 textarea 光标重置到末尾，对端每敲一个字本地光标就跳走。新增 `mapCaret()`：走一遍 diff，按「光标之前删除则回退、之前插入则前移」把旧偏移映射到新正文，并用 `setEditorText()` 统一所有写入点（`applyTextState` / `applyLoadedText` / `applyRemotePatch` / `ackInflight` / `mergeAndResync`）。patch 分支原有的 `setSelectionRange` 也从「按新长度截断」改为真正的偏移映射。
2. **远端编辑不再打断中文输入法** — 组合态期间（`compositionstart` → `compositionend`）绝不写 `textarea.value`，否则 IME 组合缓冲被销毁、正在拼的字丢失。远端正文暂存为 `pendingRemoteState(force)`，在 `compositionend` 提交后连同本地已提交文本一起 rebase。同时组合态期间**暂停发送**：此时发出的 patch 基于已过期的版本号必然被 nack，而其 HTTP 重试会覆盖掉刚收到的远端编辑。blur 作为 `compositionend` 未触发时的兜底。
3. **离线队列不再撑爆 localStorage 并静默丢数据** — 原实现每个 300ms 防抖周期追加一条、每条各存一份全量 `sentText`，50KB 文档断网两分钟即可产生约 20MB，远超 ~5MB 配额；`setItem` 抛错被 `catch {}` 吞掉，编辑静默丢失而「待同步」横幅仍显示。队列改为**塌缩成单条**（始终从已确认 shadow 直接 diff 到最新正文，与原来的链式队列等价但极小）；`state.setPatchQueue` 在配额失败时降级为只保留最新一条并 toast 提示，不再静默。
4. **每次编辑的广播从两份全文档降为一份** — `padService.applyPatch` 原来同时广播 `patch`（已含全量 `text`）和 `text-update`（又一份全量快照）。后者 100% 被客户端丢弃：`patch` 已把本地版本推到 N，快照的 `version <= textVersion` 守卫直接返回。删除重复广播，出向带宽与 JSON 序列化 CPU 减半；`patch` 帧保留 `data`（diff 很小）作为无权威正文时的兜底。
5. **元数据查询不再读取正文** — 新增 `db/pads.ts` 的 `findByIdMeta` / `findAllMeta` / `count` 与 store 的 `findAllPadMeta` / `countPads`。`/api/state`（每次 `pad-created` / `pad-updated` / `pad-deleted` 广播都会让所有客户端重打）与搜索鉴权原先 `SELECT *`，把每个 Pad 的最多 100KB 正文读进内存只为取几个字段。
6. **搜索路由减少查询与编译** — 每条结果由 `pads.findById`（整行）改为 `findByIdMeta`；`searchSnippet` 的两条 SQL 改为按数据库句柄缓存的 prepared statement（原先每条结果编译一次，20 条即 20 次）。
7. **`updateText` 不再回读整行** — 改用 `RETURNING text_version, <meta>`，只取标量列；调用方本来就持有刚写入的正文。
8. **堵住加锁 Pad 的连接数缺口（安全）** — 加锁 Pad 的 socket 要等首条 `auth` 消息（最长 1.5s）才进入 `connections.add()`，在此之前 `MAX_WS_CONNECTIONS` 与 `MAX_WS_CONNECTIONS_PER_IP` 都看不到它，可被无限堆叠。现在 `connection` 事件一开始就登记 pending 计数（全局 + 按 IP），`finalizeConnection` 时升级为正式连接，`close` 时统一释放；pending 连接不进 `padClients`，不会被广播 / 心跳扫到。
9. **`patch-ack` 版本号改用 `typeof === 'number'`** — 原先 `if (msg.textVersion)` 在版本为 0 时不生效。
10. **`state.padSync` 不再无限增长** — `seenOperations` 每 Pad 上限 1 万条；现在按 LRU 保留最近 5 个 Pad 的去重缓存（其余 Pad 的 shadow / 版本 / in-flight 状态保留，离线 diff 仍依赖它）。
11. **切回前台强制重同步** — 新增 `visibilitychange` 监听：页面重新可见且无待发送编辑时主动 `loadPadContent()`，修复移动端切后台再回来后持陈旧正文继续 diff 的问题。

### 有意不做的一项

- **FTS trigram 节流重建** — 触发器 `pad_au` 目前每次 patch 都同步全量重建索引。改为「脏标记 + 定时批量重建」需要 `DROP TRIGGER` 迁移（现有库上的 `CREATE TRIGGER IF NOT EXISTS` 不会替换旧触发器），且会引入搜索最终一致，与「写入后立即可搜」的现有测试契约冲突。收益（编辑路径 CPU）暂不抵风险，留待后续单独评估。

### 自托管部署优化

面向「部署到自己的服务器」的改造，形态为 **Docker Compose + Caddy 自动 HTTPS**（应用不直接暴露端口，Caddy 为唯一入口）。完整流程见 `docs/DEPLOYMENT.md`。

### 修复

1. **资源限制此前形同虚设** — `docker-compose.yml` 原用 `deploy.resources.limits`（512M / 1 CPU），该文件自身注释已说明其仅在 Swarm 模式或 `--compatibility` 下生效，标准 `docker compose up` **完全不应用**。改用标准 compose 真正生效的服务级 `mem_limit` / `cpus`。
2. **转换内存峰值与容器上限冲突（会 OOM）** — `MAX_CONCURRENT_CONVERTS = 3` 与 worker 堆 `512MB` 均为硬编码，峰值 1.5GB，远超 512M 限制，一转换即被 OOM kill。现改为环境变量可配（`CONVERT_MAX_CONCURRENT` / `CONVERT_WORKER_HEAP_MB`，默认值保持 3 / 512 以兼容既有行为），compose 按小机型调优为 2 × 256MB，并给出内存预算公式。
3. **启动配置告警从未触发** — `PUBLIC_ORIGIN` 有 `http://localhost:<port>` 兜底值，故 `if (isProduction && !PUBLIC_ORIGIN)` 恒为假，该告警是死代码。新增 `productionConfigWarnings()` 直接检查原始 env，并补充四类自托管高频误配告警（http 源导致 Secure Cookie 失效、`TRUST_PROXY_HOPS=0` 导致限流共用桶、`ADMIN_TOKEN` 未设、`SESSION_SECRET` 过短）。**只告警不抛出**：配置错误引发启动循环比配置降级更糟。
4. **`TRUST_PROXY_HOPS` 两处不一致** — `.env.example` 声明、`app.ts` 直读 `process.env`、而 `config.ts` 未导出。统一由 `config.ts` 解析并导出（`parseNonNegativeInt`，接受 0 = 无反代），`app.ts` 改为引用。
5. **健康检查全量加载** — `/api/health` 用 `db.pads.findAll()` 仅为取数量，每 30 秒把所有 Pad 正文（每个最多 100KB × 50）读进内存。改用 `COUNT(*)`；并为 `db.files` 补了 `count()`（原只有 `findAll()`）。
6. **日志敏感信息泄露面** — Pad 解锁 token 走 `X-Pad-Token` 头、会话走 cookie，任何打印请求对象的代码都会把长期凭证写进日志（自托管环境下常与数据目录同盘）。新增 pino `redact`，对 `cookie` / `authorization` / `x-pad-token` / `password` / `token` 脱敏为 `[REDACTED]`。

### 新增

7. **存活 / 就绪探针分离** — `/api/health` 为存活探针，**不碰数据库**（Docker 连续失败会重启容器，不能让繁忙的 SQLite checkpoint 误杀健康进程）；新增 `/api/health/ready` 为就绪探针，查库并返回 `pads` / `files`，库不可用时 503。
   > ⚠️ **契约变更**：`pads` / `files` 字段从 `/api/health` 移至 `/api/health/ready`。外部监控若读取这两个字段需改指就绪端点。
8. **访问日志增强** — 原仅记 `method / path / ip`。现改为在响应 `finish` 时记录，补充**状态码与耗时**，按级别分流（4xx warn、5xx error），并跳过健康检查请求（每 30 秒一次，否则刷屏）。
9. **容器安全加固** — `read_only: true` + `/tmp` tmpfs、`cap_drop: [ALL]`、`no-new-privileges:true`、`init: true`（回收僵尸进程并正确转发 SIGTERM）；应用不再发布宿主机端口。
10. **日志滚动** — json-file 驱动配 `max-size: 10m` / `max-file: 3`，防止日志无限增长占满磁盘。
11. **部署与运维脚本** — `scripts/deploy.sh`（备份 → 打回滚标签 → 构建 → 重启 → 等就绪，**失败自动回滚**）、`scripts/backup.sh`（经 SQLite backup API 取一致性快照 + 上传文件归档 + 保留期清理）、`scripts/sqlite-backup.js`。
    > 备份**不能**用 `cp store.db`：服务运行时库旁有 `store.db-wal`，直接拷贝主文件会拿到半个 checkpoint 的损坏数据。
12. **`.env.example` 补全** — 补齐 8 个代码已生效但未文档化的变量（`NODE_ENV`、`DATA_DIR`、`LOG_LEVEL`、`MAX_WS_CONNECTIONS`、`MAX_WS_CONNECTIONS_PER_IP`、`WS_PATCH_WINDOW_MS`、`MAX_WS_PATCHES_PER_WINDOW`、`TRUST_PROXY_HOPS`），并按用途分组注释。

### Test Coverage

- **75/75 测试通过**；`tsc --noEmit` 零错误；ESLint 零告警
- 新增「加锁 Pad 的未认证连接计入每 IP 上限」回归用例；既有 patch 广播用例补「每次编辑只产生一个广播帧」断言
- 健康检查用例由「只断言 `/api/health`」扩展为**同时校验存活与就绪两个端点**，并保留原有 `pads === 1` 断言（移至就绪端点）后补 `uptime` 与 `files` 断言——属补强而非削弱
- `scripts/backup.sh` / `scripts/deploy.sh` 通过 bash 语法校验（`bash -n`）、`scripts/sqlite-backup.js` 通过 `node --check`；`docker-compose.yml` 通过 YAML 解析校验

### 未验证项

- 运行环境无 Docker / shellcheck，故以下内容**仅通过静态校验，未经实机运行验证**：`docker-compose.yml` 实际启动、`read_only: true` 与该应用的兼容性、`Caddyfile` 配置、`deploy.sh` / `backup.sh` 的实际执行与回滚路径。
  首次部署时请先按 `docs/DEPLOYMENT.md` 第 3 节逐步验证；`read_only` 若导致启动失败，文档第 9 节已给出定位与处置方式。

---

## [1.1.3] - 2026-07-12

### Security Hardening（Pad unlock / 搜索 / 转换）

基于代码审查的安全加固与行为对齐：

1. **搜索片段 XSS 修复（Critical）** — FTS5 `snippet()` 不再用字面量 `<mark>` 包裹用户正文（用户可写入 `</mark>…` 绕过 escape-then-restore）。服务端改用私有区定界符 `U+E000` / `U+E001`；客户端先 `escapeHtml` 全文，再只把定界符还原为 `<mark>`。
2. **Unlock token 全面禁止 query 串** — `requirePadUnlock`、文件下载/上传、搜索、`/api/state` 只认 `X-Pad-Token` header。客户端下载/预览改为 `fetch + header + blob URL`；`beforeunload` 兜底写入改用 `fetch({ keepalive: true })` 带 `X-Pad-Token` 头（`sendBeacon` 无法带请求头，故弃用），body 超 60KB 时跳过，由按 pad 隔离的离线队列兜底（写 localStorage，重连补发）。
3. **多 token header** — `X-Pad-Token` 支持逗号分隔多个 unlock token；`extractPadTokens` / `hasValidUnlockToken` 在 search、state、download、upload、改密路径共用。
4. **搜索 + state 门禁** — 加锁 Pad 的正文/snippet 不出现在搜索结果中，除非请求携带该 Pad 的有效 unlock token；`/api/state` 同样隐藏加锁 Pad 的文件元数据。客户端搜索/state 自动附带全部已存 token；解锁成功后 `refreshPads()` 立即刷新文件列表。
5. **WS 写路径复检锁** — 建连时把 unlock token 存到 `ws.unlockToken`；每次 `applyPatch` 再校验，失效返回 `{ locked: true }` 并由服务端 `close(4403, 'Pad locked')`。`applyPatch` 统一返回结构体（`ok` / `notFound` / `denied` / `locked`），不再混用 `null`。
6. **`padId` 误归属收紧** — 服务层去掉 `file.padId ?? 1` 的强制默认，避免挂到错误 Pad；无 `padId` 的遗留/孤儿文件改回仅按 `canAccessFile` 鉴权显示（既不泄漏加锁 Pad 元数据，也不再误隐藏可访问文件）。加锁 Pad 的文件元数据在未携带有效 unlock token 前仍对 `/api/state` 不可见。
7. **`CONVERT_MAX_BYTES` 默认 100MB** — 与上传上限对齐（原 10MB）；客户端 `convertCapabilities.maxBytes` 与 README 同步。可用环境变量覆盖。

### Test Coverage

- 74/74 单元测试通过；`tsc --noEmit` 零错误

---

## [1.1.2] - 2026-07-08

### 公开 Pad 文件删除权限放宽（有意为之）

公开 Pad（`ownerUserId` 与 `creatorCode` 均为空）上，**任意已登录用户均可删除 / 清空文件，忽略 owner 匹配**；匿名删除仍被拒绝（单文件 401、批量 403）；私人 Pad 权限不变。

- **背景**：身份由浏览器自动注册，每次服务重启使旧会话失效并产生新身份，旧身份上传的文件因 owner 不匹配而无法被新身份删除。放宽后单人本地场景可正常管理自己的全部文件。
- **安全权衡**：该放宽对「共享 / 多人部署」会削弱文件访问控制（任意登录用户可删他人文件）。当前版本默认保留此行为以保障单人本地体验；严格模式请在共享前通过设置 `ADMIN_TOKEN` 并评估（详见 README「访问控制模型」）。
- 同步更新 `tests/identity.test.js` 断言：公开 Pad 上普通登录用户删 / 清空文件现预期为 200。

### 其他修复与改进

- **上传大文件永久卡死修复（严重）** — 几百 KB 以上的文件上传会永远停在「Uploading…」，服务端收完 body 却从不返回。根因：中断检测用 `req.on('close')` + `req.destroyed`，而 `req.destroyed` 在请求正常结束时也会变 `true`；较大的 multipart body 使 `close` 早于 busboy 的 `finish` 触发，被误判为中断 → 销毁正在写入的文件流 → busboy `finish` 里 `await fileWritePromise` 永不 settle → 请求悬挂。改用 `req.on('close')` + `!req.complete`（`req.complete` 为 `true` 表示 body 已完整接收，属正常结束）。已验证 800KB / 2.8MB PDF 上传返回 200 并完整落盘，真正的中途中断仍正确清理半成品；同时规避了已弃用的 `req.on('aborted')`。
- **pdf-parse v2 迁移（严重）** — 升级到 pdf-parse v2.4.5 后 **所有 PDF → Markdown 转换失败（HTTP 422）**：v2 移除了默认导出函数，改为 `PDFParse` 类。`convert-worker.js` 改用 `new PDFParse({ data })` → `getText()`，并在 `finally` 中 `destroy()` 释放资源。
- **IPv6 私网识别补全** — `security.ts` 的 `isPrivateIp` 在剥离 `::ffff:` 前缀前先去除 IPv6 方括号（`[::1]` / `[fd00::1]`），修复方括号形式 IPv6 主机被误判为公网导致 CSRF 403 / WS 4400。
- **`SESSION_SECRET` 开发期持久化** — 未显式设置时持久化到 `DATA_DIR/.session_secret`（已被 `.gitignore` 忽略，权限 `0600`），使会话在重启后有效；生产环境仍强制要求显式设置。
- **代码去重** — 提取 `isPublicPad(pad)` 辅助函数，`deleteFile` / `clearFiles` 复用；`clearFiles` 权限判断合并为单一 `canClear` 守卫。
- **粘贴上传文件** — `files.js` 新增全页 `paste` 监听：⌘/Ctrl+V 可上传剪贴板中的文件（访达/资源管理器复制的文件）或截图（自动命名 `pasted-<时间戳>[-N].<ext>`），复用拖拽的确认流程；剪贴板仅含文本、或焦点在正文且仅为图片时不拦截（后者仍由 `text-sync.js` 内嵌为 base64）。`index.html` 空状态提示同步为「Drag, paste, or click Upload」。
- **hotkeys-js 容错** — `shortcuts.js` 在 `hotkeys` 全局缺失时静默跳过，不再中断整条初始化链。
- **限流范围收窄** — 单文件删除移出专用删除限流（仅受通用限流保护），批量清空保留独立 `clearFilesLimiter`（max 5）。
- **CSP 调整** — `app.ts` `scriptSrc` 重新允许 `https://cdn.jsdelivr.net`（alloyfinger 经 CDN 加载且已配 SRI `integrity`）。
- **匿名删除统一 401** — `routes/files.ts` 对任意文件的匿名删除返回 401（原仅对无主文件）。

### 可靠投递状态机重构（每 Pad 隔离、单 in-flight）

将前端的协同同步模型从「全局 shadow + 多个并行未 ACK patch」改为 **每 Pad 一个 confirmed shadow + 一个 in-flight operation + 一个 pending target text**（`state.padSync[padId]`），彻底消除在全局数组与并行 patch 上反复补状态的脆弱性。修复 6 个可靠投递问题：

- **P1 并行 patch 串文** — `text-sync.js` 仅在 ACK 后才推进 shadow 并计算下一条；同一 shadow 上只允许一个 in-flight，避免 `""→"A"` 与 `""→"AB"` 并发时被服务端依次应用成 `AAB`。
- **P1 上锁 Pad 认证失败丢队列** — 离线入队不再提前推进 shadow；队列改为在认证完成的 `hello` 之后才 flush，invalid unlock token 时队列完整保留。
- **P1 切换 Pad 串号** — `switchPad` 在切换前先把旧 Pad 的 in-flight / 待发送文本折叠回其离线队列；每个 WS 实例记录所属 `padId`，断线重排只处理自己的 Pad，旧 socket 的 `onclose` 因实例检查直接返回，不会把旧 patch 串入新 Pad。
- **P1 旧 Pad HTTP 响应写新 Pad** — `requestToken` 改为每 Pad 单调递增、永不复位；409 合并路径捕获并贯穿原始 `padId` + `sync`，陈旧响应（来自旧 Pad）直接丢弃。
- **P2 旧 GET 覆盖新 WS** — `applyTextState` 增加版本守卫，版本低于当前确认的 GET 不再覆盖正文（防止 WS v11 先到、GET v10 后到导致持有 v10 却标记 v11）。
- **P2 图片 2MB 上限与 100k 字符服务端限制冲突** — 粘贴内嵌前按 base64 长度（>75KB）提前拦截并提示，新增 E2E 覆盖该边界（~60KB PNG 被拒、正文不变）。

### Test Coverage

- 74/74 单元测试 + 17 E2E 全部通过
- typecheck + lint 零错误

---

## [1.1.1] - 2026-07-07

### Code Review Hardening (10 项)

基于全量代码审查的修复与加固：

1. **`padId` 兜底模式修正** — 删除/清理文件时 `(f.padId || 1)` 改为严格相等 `(f.padId === padId)`；`fileService` / `db/files` / `db/sqlite` 的默认查找 `|| 1` → `?? 1`（仅在 `null`/`undefined` 时回退，避免有效 `padId` 被误默认）
2. **`DiffMatchPatch` 单例（后端）** — `padService` 提升为类字段并在构造函数初始化一次，不再每次 `applyPatch` 新建实例（减少 GC 压力）
3. **发送端 `lastSyncedText` 时序** — `text-sync.js` 将 `state.lastSyncedText = currentText` 移到 `ws.send()` 之后，避免断连时本地影子领先于服务端而产生内容分叉
4. **搜索高亮修复** — `search.js` 仅当存在服务端生成的 `<mark>` 片段时按 HTML 渲染，否则转义文本（修复高亮失效，且无 XSS 风险）
5. **WebSocket `maxPayload`** — `ws/index.ts` 设置 `maxPayload: JSON_BODY_LIMIT`（2MB），防止超大帧耗尽内存（WS 帧绕过 Express body 限制）
6. **CSP 收紧** — `app.ts` `scriptSrc` 移除未使用的 `cdn.jsdelivr.net` 放行，与「禁止 CDN 加载脚本」策略一致
7. **`/api/auth/verify` 补 `checkOrigin`** — 与 `/register` / `/logout` 保持一致，统一 CSRF 防御
8. **邀请 `maxUses` 原子强制（纵深防御）** — `db/invitations.addGrant` 改为事务内「先条件递增再插授权」，命中上限时回滚并抛 `INVITE_LIMIT_REACHED`；`inviteService.redeem` 转换为 `GoneError`，杜绝 orphan 授权行
9. **`DiffMatchPatch` 单例（前端）** — `text-sync.js` 提取模块级 `getDmp()` 单例，替换 4 处 `new window.diff_match_patch()`

> 注：审查中报告的首项「`::root` 选择器拼写错误」经核验为误报，`public/style.css` 实际已为 `:root`，全站样式正常，无需改动。

### Security Hardening（额外 3 项）

基于二次安全审查的补充修复：

10. **IPv6 ULA 私网识别补全** — `security.ts` 的 `isPrivateIp` 正则由 `/^fc[0-9a-f]/` 改为 `/^f[cd][0-9a-f]/`，同时覆盖 `fc00::/8` 与 `fd00::/8`（`fc00::/7`）。原写法遗漏了实际部署中最常用的 `fd00::/8`，导致使用该类局域网 IPv6 地址的客户端在 `PUBLIC_ORIGIN` 未显式配置时，CSRF 检查返回 403、WebSocket 握手被关闭（4400）。该函数在 HTTP `checkOrigin` 与 WS `isAllowedOrigin` 共用，一处修复两端生效
11. **`/register` 不再回显 session token** — 响应体由 `{ code, token, expiresInDays }` 改为 `{ code, expiresInDays }`。token 仅通过 HttpOnly cookie 下发，杜绝页面任意 XSS 通过响应体窃取凭据、使 HttpOnly 防护形同虚设的问题。对应测试已改为断言 `data.token === undefined`
12. **`/logout` 撤销前校验签名** — 原实现对任意 `x-session-token` 字符串直接写入 `revoked_tokens` 表，攻击者可借此灌表造成存储膨胀（DoS）。现对 cookie 与 header 两路 token 均先经 `verifySessionToken` 验签，仅结构合法且签名有效时才撤销

### Test Coverage

- 72/72 测试全部通过（较 1.1.0 新增 4 个用例，含 WS patch 速率限制、并发 patch 等；`identity.test.js` 强化 token 不回显断言）
- 修复后 typecheck + lint 零错误

---

## [1.1.0] - 2026-07-05

### Patch-based Collaborative Editing

告别全量文本广播。引入 [diff-match-patch](https://github.com/google/diff-match-patch) 实现真正的并发安全同步。

- **客户端**维护 `state.lastSyncedText` 作为 patch 计算基准；输入时通过 `dmp.patch_make` 生成 patch，**只发送 patch（带宽节省 90%+）**
- **服务端** `padService.applyPatch()` 从 DB 读当前文本 → `dmp.patch_apply()` → 保存 → 广播 `{ type: 'patch', data }`；接受/拒绝取决于 `results` 数组是否有 `false`
- **接收方**用 `patch_apply` 合并到本地 textarea，光标位置尽力保留（截断到 `newText.length`）
- **WS 协议**新增消息类型 `patch` / `patch-ack`；广播 payload 加 `senderId` 防回环
- **回退路径** WS 不可用时仍走 HTTP `PUT /api/pads/:id/text`（保留全量上传兜底）

### Offline Resilience

- **离线队列** 断网时 patch 暂存 `localStorage`，key 按 `padId` 隔离（`patch-queue:${padId}`）
- **`onopen` flush** 重连后按序发送队列
- **beforeunload 兜底** 关闭页面前如有未同步编辑，强制入队
- **离线横幅** `<div id="offline-banner">` 黄色固定顶栏，状态可视化

### SQLite Full-Text Search (FTS5)

- **`pad_search` 虚拟表** trigram 分词，列：`id UNINDEXED`, `title`, `content`
- **3 个触发器** `pad_ai` / `pad_ad` / `pad_au` 自动同步索引（零代码侵入）
- **`/api/search?q=...`** 端点：分词 → 短语包裹 → AND 拼接 → `MATCH` → `bm25` 排序
- **访问控制** 结果按 `padService.canAccessPad()` 过滤（私有 pad 对非授权用户不可见）
- **高亮片段** `snippet(pad_search, 2, '<mark>', '</mark>', '…', 32)` 函数式返回
- **WAL + busy_timeout=5000** 消除 99% SQLITE_BUSY

### Experience Polish

- **Markdown TOC** preview 渲染后自动提取 h1-h3，右侧悬浮目录，点击平滑滚动
- **Ctrl/⌘ + Shift + F** 全文搜索快捷键，header 搜索图标 + 下拉结果
- **图片粘贴** textarea 拦截 `paste` 事件，>2MB 拒绝，自动转 base64 插入为 `![](data:...)`
- **本地 vendor** `diff-match-patch` 复制到 `public/vendor/`，避免外网 CDN 依赖 + CSP 冲突
- **暗黑模式 CSS 兜底** `@media (prefers-color-scheme: dark)` 纯 CSS fallback
- **WS unlock token 移出 URL** 改用首条消息 `{ type: 'auth', padToken }`，避免代理/服务器 access log 泄露
- **WS padToken 鉴权** 加超时 1.5s；socket 关闭自动清除 timer

### Code Review Fixes

5 项 Critical 修复：

1. **broken imports** `pads.js` / `shortcuts.js` 仍从 `ws.js` 导入已下沉的 `sendTextNow` / `applyTextState` → 改从 `text-sync.js` 导入
2. **CSP 不允许 cdnjs** → 把 `diff-match-patch` 包装为 `public/vendor/diff_match_patch.js` 自带
3. **`/api/search` 无访问控制** → 用 `db.pads.findById(r.id)` 拿完整 pad 走 `canAccessPad()` 过滤
4. **offline queue 未 pad 隔离** → localStorage key 改为 `patch-queue:${padId}`
5. **`patch_apply` 结果未校验** → 服务端/客户端都检查 `results.some(r => !r)` 失败则拒绝/回退

4 项 Warning 修复：

- CDN 404（`text/` 路径错误）→ 改 cdnjs
- `searchSnippet` 假 FTS5（直接 substr）→ 真正用 FTS5 `snippet()`
- `searchSnippet` 列索引错（1=空 title）→ 改为 2（content）
- offline queue 缺持久化 → localStorage getter/setter + beforeunload 兜底

### Misc

- **类型化** `WsPatch` 加入 `WsMessage` union，含 `senderId: string | null`
- **logger** `padService.applyPatch` 4 种失败模式分别 `logger.warn`（不再静默返回 null）
- **vendor 静态服务** `app.use('/vendor', ...)` 暴露给浏览器

### Test Coverage

- 68/68 测试全部通过（+2 来自新 FTS5 路径）
- 修复后 typecheck + lint 零错误

---

## [1.0.2] - 2026-06-27

### Six-Phase Refactor

按 `CoMark-Notepad优化方案utl版.md` 完成全量架构升级，从单文件 `server.js` 迁移至模块化分层架构。

#### Phase 1 — 服务端模块化拆分
`server.js` 单文件 → `src/` 下 43 个 TypeScript 模块（routes / middlewares / ws / utils / auth / store / services / validators / db）

#### Phase 2 — 数据层抽象 + Zod 运行时校验
- `DataStore` facade 统一 26 个方法接口
- 9 个 Zod Schema 覆盖所有写操作路由
- `z.infer<>` 自动推导 TS 类型

#### Phase 3 — 前端模块化
`public/app.js` 单文件 → `public/js/` 下 10 个 ES Module 文件

#### Phase 4 — TypeScript 渐进式迁移
- 全部 `.js` → `.ts`
- `strict: true`
- Source Map 可用
- 构建产物 ~768KB

#### Phase 5 — SQLite 替换 JSON 存储
- `better-sqlite3` WAL 模式
- 外键约束 + CASCADE 删除
- 9 个索引
- JSON→SQLite 幂等迁移 + 自动备份

#### Phase 6 — 工程化与质量
- ESLint + Prettier + simple-git-hooks + GitHub Actions CI
- Docker 多阶段构建优化（非 root + 无构建工具）

### Security Hardening (preserved)

- HMAC-SHA256 / scrypt / `timingSafeEqual` / `SameSite=Strict` / Rate Limit / Origin 校验全部保留

### Code Review Fixes

- CI YAML 去重
- `||` → `??` mapper 修复
- `access_grants` 外键约束
- `errorHandler` null guard
- IJSONStore 接口对齐
- Pad ID AUTOINCREMENT
- 回滚免责声明

---

## [1.0.1] - 2026-06-26

### UTL 分层重构

按照 `CoMark-Notepad优化方案utl版.md` 完成全量架构升级，从单文件 `server.js` 迁移至模块化分层架构。

#### 新增目录结构

```
src/
├── server.js          # 入口：DI 组装、HTTP/WS 启动、优雅关闭
├── app.js             # Express 实例、全局中间件挂载
├── config.js          # 环境变量与全局常量
├── utils/             # 无状态纯函数工具层
├── middlewares/        # 全局/路由级中间件
├── auth/              # 身份认证与鉴权
├── db/                # 数据访问层 (Repository 模式)
├── services/          # 核心业务逻辑层
├── ws/                # WebSocket 实时协作
└── routes/            # HTTP 接口层 (薄控制器)
```

#### 核心架构改进

- **全局错误处理**：Service 层统一抛出 `AppError` 体系异常，Route 层 `next(e)` 透传，`errorHandler` 中间件统一映射 HTTP 状态码
- **纯业务层解耦**：Service 方法签名不接收 `req`/`res`，仅接收纯数据参数 (`userId`, `isAdmin`, `padId` 等)，可脱离 HTTP 环境独立测试
- **防抖 + 原子双轨写入**：`store.js` 高频更新用 `save()` 防抖，关键操作用 `flush()` 原子写入，杜绝 JSON 文件损坏
- **Token 撤销闭环**：`revokeToken` 使用 `flush()` 立即持久化，消除 200ms 防抖窗口内的宕机丢失风险
- **循环依赖打破**：提取 `db/revokedTokens.js` 中间模块，消除 `auth/session.js ↔ db/store.js` 循环引用
- **WebSocket padToken 鉴权**：加密 Pad 的 WS 连接必须持有有效 unlock token

### Code Review 修复 (7 项)

#### 路由层净化

| 指标 | 修复前 | 修复后 |
|------|--------|--------|
| 路由层 `service.db.*` 穿透 | 11 处 | **0 处** |
| 路由层 `broadcast` 直接调用 | 1 处 | **0 处** |
| 路由层 `res.status()` 硬编码 | 25 处 | **2 处** (sendFile 回调例外) |
| `convert.js` 错误字符串映射 | 6 行 | **0 行** (Service 直抛正确 statusCode) |
| `pads.js` password 路由业务逻辑 | ~20 行 | **3 行** (移入 padService) |

#### 具体修复

1. **`requirePadUnlock` 中间件化** — 提取 `security.js` 工厂中间件，消除 7 处 pad lock 重复检查
2. **Service 层新增 getter 方法** — `padService.getPadById()`、`fileService.getFileById()`、`convertService.getFileById()`，路由层不再穿透 db
3. **`padService.updateText()`** — 封装 db 写入 + broadcast，路由层不再直接操作数据
4. **`padService.setPassword()`** — 新增 `unlockToken` 参数，支持 unlock token 或 current password 双认证，自动区分 401/403
5. **`convertService` 错误类型修正** — 新增 `ServiceUnavailableError`(503)、`RequestTimeoutError`(504)，415/422 使用精确 `AppError` 构造
6. **路由层统一 `throw AppError`** — `invitations.js`、`auth.js`、`pads.js`、`files.js` 全部改用 `throw UnauthorizedError/BadRequestError` 替代 `res.status()`
7. **`headersSent` 防御** — `fileService.upload` 和 upload 路由 catch 块添加 `res.headersSent` 保护，防止流式上传中途断开导致进程崩溃

### Docker 修复

- `Dockerfile` 适配 `src/` 目录结构：`COPY src/ ./src/`、`CMD ["node", "src/server.js"]`

### 测试

- 66/66 测试全部通过
- 循环依赖检测 (madge)：仅 `ws/index.js` 误报，实际无循环

---

## [1.0.0] - 2026-06-15

Initial release.

- LAN real-time collaborative notepad with WebSocket sync
- File upload/sharing with MIME type detection
- Pad password protection with unlock token mechanism
- Invitation system for access control
- File-to-Markdown conversion (PDF/DOCX/XLSX/PPTX/images/HTML/CSV)
- Dark/light theme support
- Mobile-responsive UI
- Docker deployment support
