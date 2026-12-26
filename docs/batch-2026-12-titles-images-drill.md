# 第二批：Pad 标题 · 图片走附件 · 备份恢复演练与 E2E（2026-12）

> **v2.0.0 归档说明**：本文记录 v1.x（Node.js）时期的设计与调研过程；自 v2.0.0 起后端已由 Rust 全面重写并完整保留既定行为契约，最新架构与运维方式请参阅 [README.md](../README.md)、[AGENTS.md](../AGENTS.md) 与 [DEPLOYMENT.md](DEPLOYMENT.md)。

> **前置阅读**：[performance-and-data-security-2026-12.md](performance-and-data-security-2026-12.md)（上一轮：性能与数据安全专项）· [revision-history-and-trash.md](revision-history-and-trash.md)（修订历史 / 回收站）· [competitive-analysis.md](competitive-analysis.md) §6（第一轮路线图）
>
> **本文是什么**：v1.4.0 之后的三项改进的设计与验收。每项都先核对过代码现状再立项，不是照搬旧路线图。
>
> **代码基线**：v1.4.0（`f9c7de0`），152/152 集成测试，17/17 E2E。

---

## 0. 摘要

1. **Pad 标题**。标签页现在只显示编号（「3」「7」），没法命名，搜索表的 `title` 列从建表起一直是空的。本批给 Pad 加显式标题，并给未命名的 Pad 从正文第一行推导一个默认标题（Memos 的做法）。上锁的 Pad 在解锁前不显示标题 —— 标题是内容，和文件名、正文同一口径。
2. **粘贴图片改走附件**。现在粘贴的图片以 base64 写进正文，超过约 56KB 直接拒绝 —— 也就是几乎所有截图。改为上传到该 Pad 的附件、正文里留一行 Markdown 引用。顺带补上一个缺的环节：**Pad 正文此前从未被当作 Markdown 渲染过**（现有的「预览」只渲染文件列表里的 `.md` 文件），所以同时加一个正文预览，图片在那里可见。
3. **两类自动化验证**。v1.4.0 的修订历史、回收站、hash 路由没有任何浏览器测试；容器内的备份 → 恢复从未在 CI 里真跑过。本批补齐，并在写 CI 的过程中又抓到一个真实缺陷（§1.2）。

---

## 1. 立项前核实的现状

### 1.1 已确认的能力缺口（均有代码位置）

| 现象 | 证据 |
|---|---|
| Pad 无法命名，标签页只显示编号 | `public/js/pads.js` 的 `addPadBtn`：`btn.textContent = label \|\| pad.id` |
| 搜索表的标题列是死列 | `src/db/sqlite.ts`：`pad_ai` 触发器与启动对账都写的是 `''` |
| 粘贴的图片超过约 56KB 被拒 | `public/js/text-sync.js` `handleImagePaste`：`dataUrl.length > 75000` 即拒绝 |
| Pad 正文没有渲染视图 | `marked` / `DOMPurify` 只在 `public/js/preview.js` 里用于渲染**文件**；编辑器是纯 `<textarea>` |
| 附件下载不能直接当图片用 | `src/routes/files.ts`：`Content-Disposition: attachment`，且上锁 Pad 需要 `X-Pad-Token` 请求头（`<img>` 发不了） |
| 修订历史 / 回收站 / 路由没有 E2E | `tests/e2e/` 只有 basic / collaboration / password 三个 spec |

### 1.2 写 CI 时发现的真实缺陷：`restore.sh` 在标准部署下跑不通，且会跳过最关键的一步

`scripts/restore.sh` 的顺序是：`docker stop` → `docker cp` 替换库文件 → **`docker exec` 删除 `-wal` / `-shm`** → `docker exec` 解压附件 → `docker start`。

`docker exec` 对已停止的容器会直接报错。于是在 `set -e` 下脚本停在第三步：**库文件已经被换成快照，但旧的预写日志还在**。之后无论谁把容器启动起来，SQLite 都会把旧 WAL 回放到刚恢复的库上 —— 正是这个脚本注释里写的「漏掉就会静默损坏数据的那一步」。

与上一轮的 S10（`backup.sh` 在容器里找不到依赖）是同一类问题：脚本只在宿主机上手工演练过，没有走过它在文档里的调用路径。v1.2.5 的「备份恢复演练」是在宿主机直跑等价命令的，所以没暴露。**这正是「CI 里真跑一遍」要防的事**，本批一并修掉（§4）。

---

## 2. Pad 标题

### 2.1 规则

**有效标题**（effective title）按顺序取第一个非空的：

1. **显式标题** —— 用户通过「重命名」设置，存在 `pads.title`。
2. **推导标题** —— 正文第一个非空行，去掉 Markdown 装饰（`#`、`>`、列表符号、`**`、`` ` `` 等），折叠空白，超过 30 个字符截断并加 `…`。只看正文开头 400 个字符。只有图片的行不算标题，取下一行。
3. **无** —— 客户端回退显示编号。

**可见性**：上锁（有口令）的 Pad，在本次请求未持有效解锁令牌时，`title` 一律返回 `null`。理由：推导标题直接来自正文；显式标题是所有者写的内容描述。两者都与「上锁 Pad 的正文、文件名在解锁前不可见」的既有口径一致（`getState` 对文件列表就是这样做的）。

**推导标题的同步**：客户端只在拉取 `/api/state` 时拿到标题。为了让协作者看到的标签不过时，文本写入后若推导标题发生了变化，服务端在一个去抖窗口（复用 `FTS_SYNC_DEBOUNCE_MS`）后广播一帧 `pad-updated`，客户端沿用现有逻辑重拉状态。只有未命名的 Pad 才需要这件事；命名后有效标题不再随正文变化。

### 2.2 数据与接口

- `pads.title TEXT`（`ensureColumn`，幂等；NULL = 未命名）。
- `pad_search.title` 存显式标题。FTS5 的裸短语 `MATCH` 同时命中标题列与正文列，所以**现有查询不用改就能按标题搜到**；1–2 字符的 LIKE 路径补上 `s.title`。相关度用 `bm25` 的列权重向标题倾斜。
- 新增 `PATCH /api/pads/:id`，请求体 `{ title: string | null }`：
  - 权限 `canManagePad`（所有者 / 创建者 / 管理员），与设口令、删除、回滚一致；受邀成员不可重命名。
  - **经过 `requireWriteAccess`** —— 它是一条写路径。受门控的写路径从 14 HTTP + 1 WS 变为 **15 HTTP + 1 WS**。
  - 规范化：控制字符换成空格、折叠空白、去首尾空白；结果为空即清除标题（回到推导）。超过 80 个字符返回 400，不静默截断用户的输入。
  - 成功后立即广播 `pad-updated`。
- `/api/state`、`/api/search`、`/api/trash` 的每一项都带上 `title`。

### 2.3 前端

- 标签页显示有效标题；无标题时显示编号，与现在一致。标签加 `data-pad-id`，测试与脚本不再依赖标签文字。长标题用省略号，完整标题放在悬停提示里。
- 当前打开的 Pad 在本地按同一规则实时推导标题，编辑第一行时标签立即跟随，不等下一次状态拉取。
- 重命名入口：标签的右键 / 长按菜单加「重命名」，桌面端双击标签也可以。弹窗里留空保存即清除显式标题。
- 搜索结果第一行显示标题（有标题时附带编号）。
- 回收站列表显示标题（上锁的除外）。
- 浏览器标签页标题跟随当前 Pad（`<标题> · 协同研读手记`）；导出文件名优先用标题（去掉文件名里的非法字符），无标题时仍是 `pad-<id>.md`。

### 2.4 验收

- 集成测试：重命名后 `/api/state` 返回该标题；按标题能搜到（含 2 字符标题走 LIKE）；清空标题后回到推导标题；上锁 Pad 在解锁前后 `title` 为 `null` / 有值；非管理者 403；超长 400；门控模式下 `PATCH` 被拦（并入既有的 15 条清单）。
- E2E：右键重命名 → 标签立即变化 → 刷新后仍在；按标题搜索能点到这份 Pad。

---

## 3. 图片与正文预览

### 3.1 粘贴图片

在编辑器里粘贴图片时：

1. 联网 → 走现有的 `POST /api/upload`（带上 `padId` 与 `X-Pad-Token`），成功后在粘贴位置插入一行 `![<文件名>](/api/files/<id>)`，插入的文本照常走补丁同步。图片同时出现在该 Pad 的文件列表里。
2. 离线，或上传遇到网络错误 → 回退到原来的内嵌 base64（上限不变，约 56KB 且要放得进 10 万字符的正文）；放不下就提示。
3. 上传被服务端拒绝（超限、配额、无权限）→ 提示原因，不动编辑器。
4. 上传期间用户切走了 Pad → 不插入（附件已经上传并列在那份 Pad 的文件里）。

`pad_file_refs` 认的是正文里的 `files/<id>` 子串，所以新写法天然受引用保护，不会被 TTL 清理误删。已存在的内嵌图片不迁移。

### 3.2 正文预览

- 头部加「预览」按钮，快捷键 `Ctrl/⌘ + Shift + P`。打开的是当前文本的只读快照，复用现有的预览弹窗（含目录）。
- 渲染流程与文件预览相同：`marked` → `DOMPurify` → 挂载。挂载之后处理图片：
  - 引用形如 `/api/files/<id>` 的图片，先去掉 `src`，再用带 `X-Pad-Token` 的 `fetch` 取回字节，转成 `blob:` 地址赋给 `src`。**上锁 Pad 的图片因此可见，解锁令牌也依然只走请求头**（不进 URL）。
  - 内嵌的 `data:` 图片（旧写法）照常显示。
- 弹窗关闭或重新渲染时释放 `blob:` 地址。预览的是打开那一刻的文本，不随输入实时刷新。

### 3.3 验收

- E2E：粘贴图片 → 编辑器与协作者都出现 `/api/files/<id>` 引用 → 该附件可通过 `/api/files/<id>` 取回原始字节 → 预览里 `<img>` 以 `blob:` 地址加载且尺寸正确。
- E2E：离线粘贴小图 → 回退为内嵌 `data:`；离线粘贴大图 → 编辑器不变且有提示；服务端拒绝上传 → 编辑器不变且有提示。
- 既有集成测试对上传、引用保护、权限的覆盖不变。

---

## 4. 备份恢复演练（真实容器）

### 4.1 修 `restore.sh`

容器停止后不能再 `docker exec`，所以恢复动作改由一个**临时容器**完成：挂上同一块数据卷（通过 `docker inspect` 找到 `/app/data` 对应的卷名或宿主路径）和备份目录（只读），用应用自己的镜像在里面执行：

1. 把快照拷到 `store.db.tmp`，再把属主改成数据目录的属主（即应用用户），最后 `mv` 覆盖 `store.db` —— **要么是旧库、要么是新库，不会停在中间**。
2. 删除 `store.db-wal` / `store.db-shm`。
3. 有附件归档就解压，并把属主统一成数据目录的属主。

改属主这一步是必要的：`docker cp` 进容器的文件归 root，而应用以非 root 用户运行，库文件若归 root 则写不进去。原脚本没有处理这一点，之前因为走不到这里而没暴露。

### 4.2 演练脚本 `scripts/backup-drill.sh`

一条命令走完「造数据 → 备份 → 改数据 → 恢复 → 核对」：

1. 应用只能从容器内访问（Compose 里不发布宿主机端口），所以造数据与核对都在容器内用 Node 的 `fetch` 完成：注册 → 建 Pad → 写入带随机数的标记文本 → 上传一个附件。
2. 跑 `backup.sh`，断言产出了 `.db` 与 `-files.tgz`。
3. 改写文本、再上传第二个附件。
4. 跑 `restore.sh <时间戳>`。
5. 等就绪探针恢复，核对：文本回到备份时的标记、第二个附件不存在、第一个附件的字节与上传时一致。

CI 新增 `backup-restore` 任务，用仓库自带的 `docker-compose.yml` 起服务（只起应用，不起 Caddy），每次推送都跑。`DEPLOYMENT.md` 里「上线前请在自己的部署环境重跑一次」现在有了可直接执行的脚本。

### 4.3 验收

- CI 上该任务通过 —— 这是本项唯一有意义的验收：开发机没有 Docker，脚本只能在真实容器里证明自己。上一轮留给人工的那一步（「升级后手动跑一次 `backup.sh`」）到此由 CI 代劳。

---

## 5. E2E：修订历史 / 回收站 / hash 路由

- 修订历史：建 Pad → 写第一版 → 落快照 → 写第二版 → 打开历史 → 预览第一条 → 回滚 → 编辑器回到第一版。
- 回收站：建 Pad → 写内容 → 移到回收站 → 标签消失 → 回收站里恢复 → 标签与内容都在。
- 路由：直接打开 `/#/pad/<id>` 落在对应 Pad；切换 Pad 后浏览器后退回到前一个。

E2E 服务端加 `REVISION_SNAPSHOT_INTERVAL_MS=500`，让快照在一个可等待的时间内落盘（否则要等默认的 5 分钟）。

---

## 6. 明确不做

| 事项 | 理由 |
|---|---|
| 分栏实时预览 | 本批只要「图片有地方看得见」。只读快照预览已经补上缺的环节，分栏与滚动同步是独立的体验改造 |
| 迁移已存在的内嵌图片 | 需要改写用户正文，且无法区分「用户有意内嵌」与「历史遗留」。新粘贴生效即可 |
| 给下载接口加 `inline` 变体 | 用带请求头的 `fetch` + `blob:` 即可，不必新增服务端接口，也不必放宽任何响应头 |
| 标题参与回收站 / 修订的排序与筛选 | 没有需求证据 |
| 注册开关、成员角色、只读分享链接 | 属于公网多用户部署的一批，另立 |

---

## 7. 实施结果

- **Pad 标题与搜索**：新增 `src/utils/padTitle.ts`、`PATCH /api/pads/:id`（接入 `requireWriteAccess`、`checkOrigin`、`padUnlock` 与 `canManagePad`，受门控写路径更新为 15 HTTP + 1 WS = 16）、`pads.title` 列与 `pad_search.title` 同步更新（含启动对账、FTS 节流保留标题、LIKE 1–2 字符短词检索标题、bm25 标题权重倾斜 `8.0`）。上锁 Pad 未解锁前在 `/api/state`、`/api/search`、`/api/trash` 均返回 `title: null`，未命名 Pad 首行变动去抖后广播 `pad-updated`（帧内不含 `title`）。前端补齐实时首行推导同步、标签右键/长按/双击重命名、省略号截断、搜索结果标题、回收站标题、浏览器标签标题、导出文件名，以及修复 `PadService.clearTitleTimers()` 关停清理。
- **粘贴图片改走附件 + 正文预览**：`public/js/text-sync.js` 粘贴图片优先走 `POST /api/upload` 插入 `![name](/api/files/<id>)`（经 `setEditorText` 走现有补丁同步，处理上传期间切 Pad / 重解锁 / IME 组合输入），断网或网络错误时对安全图片类型（≤ ~56KB）回退内嵌 `data:`；`public/js/preview.js` 复用 `marked` + `DOMPurify` 渲染正文快照（新增头部预览按钮及 `Ctrl/⌘ + Shift + P` 快捷键），对 `/api/files/<id>` 通过带 `X-Pad-Token` 的 `fetch` 加载为 `blob:` URL 并在关闭/重渲染时释放。实施 E2E 过程中同时发现并修复两个真实缺陷：① `public/vendor/diff_match_patch.js` 泄露全局 `module`/`exports` 导致后续 `marked` / `DOMPurify` / `AlloyFinger` 走 CommonJS 分支而在浏览器为 `undefined`；② `src/routes/files.ts` `res.sendFile()` 未传 `{ dotfiles: 'allow' }` 导致 `DATA_DIR` 位于点前缀路径（如 `.e2e-data-dir`）时下载返回 500。
- **备份恢复演练与脚本修复**：修复 `scripts/restore.sh` 停机后对目标容器调用 `docker exec` 的缺陷，改用网络隔离只读根文件系统的临时容器挂载同卷，预校验 `.db` 完整性、`files` 一致性与归档条目安全，按数据目录属主统一权限并原子替换且清理 `-wal`/`-shm`，失败自动回滚；同步适配 `node:20-alpine` BusyBox（`sleep 86400`、`mv -f`、`tar -tvzf` + `NF==6`、`tar -xzof` + 显式 `chmod`）。新增 `scripts/backup-drill.sh` 与 CI `backup-restore` 任务。
- **本地验证**：
  - `bash -n scripts/restore.sh scripts/backup-drill.sh scripts/backup.sh`：通过
  - `npm run typecheck && npm run lint && npm run format:check && npm run build`：全部退出码 0
  - `npm test`：**155/155** 通过
  - `npm run test:e2e`：**28/28** 通过（桌面 1280×800 与移动端 390×844 双断点、在线图片粘贴/下载字节/预览 `blob:`/`Ctrl+Shift+P`、离线小图 `data:` 回退预览、服务端拒传、切 Pad 取消插入、超限离线拒绝、修订历史回滚、回收站恢复、hash 路由与前后台历史栈）
- **GitHub Actions CI**：推送 `main`（`347ca6e`）触发 Run `47518847498` 全量绿灯：`lint`、`test (20)`、`test (22)`、`docker`、`backup-restore`（真实 Docker Compose 隔离实例 + `backup.sh` + `restore.sh` 演练）与 `e2e` 全部 `success`。
