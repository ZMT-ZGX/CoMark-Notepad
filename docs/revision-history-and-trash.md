# 修订历史 + Pad 回收站 — 工程实施文档

> **状态**:设计完成,待实施(v2 整合版)
> **优先级**:P0(公网多用户下唯一"出事不可逆"的缺口)
> **依据**:`docs/competitive-analysis.md` P2-1、`docs/oss-gap-analysis.md` §P1、`docs/competitive-analysis-code-level.md` Etherpad/HedgeDoc 对照、2026-11-20 GitHub 实地调研(DumbPad/flatnotes/Papyra)
> **文档性质**:本文内嵌轻量 Spec(§4),可直接作为后续编码的行为契约;无独立 spec 文件,如后续拆分请同步 §4
> **版本**:v2(2026-11-20)— v1 全量保留,整合 GitHub 调研新增 Feature B(R7/R8、R2 增强),整合说明见 §0

---

## 0. 文档概述与整合说明(v2 新增)

### 0.1 文档目的

本文是 CoMark-Notepad「修订历史 + Pad 回收站」的完整工程实施文档,涵盖需求规格(行为契约)、模块设计、架构决策、实施计划与测试计划,可直接作为后续编码的行为契约。

### 0.2 信息来源与整合依据

| 来源 | 内容 | 整合方式 |
|---|---|---|
| 本文 v1(2026-11-20) | R1-R6 / M1-M3 共 29 个 Scenario、AD1-AD7、Wave 1-4 | 全量保留为基座,§1-§11 编号与交叉引用不变 |
| GitHub 实地调研(2026-11-20,三轮 API 搜索约 500 个结果) | DumbPad(★474):URL 直达、浏览器历史导航、fuzzy 搜索、修订回看、PIN 加固、PWA;flatnotes(★3284):极简自托管路线验证;Papyra(★153):同期直接竞品 | 与本特性正交的(PWA、PIN、Docker 非 root)登记到 §2.4 范围外建议;直接增强本特性的进入 Feature B(R7、R8、R2 快照预览增强、§5.8-5.9、AD8-AD11) |

### 0.3 整合原则

1. v1 的功能定义、数据结构、接口、边界条件、测试与决策**原样保留**,Feature B 增量插入并以「v2 新增」标注;
2. 冲突处理以更合理的设计为准:DumbPad 的 `?id=` query 直达依赖其自研服务端路由,CoMark `public/` 为纯静态托管(已核实前端无任何 `hash`/`pushState` 路由),故改用 hash 路由(AD8);DumbPad 的 fuse.js 客户端模糊搜索需全量正文进前端,与本项目「搜索服务端门控 + CSP vendor 最小化」冲突,故改用 FTS5 前缀匹配(AD9);
3. 无法当场调和的矛盾以「⚠️ 待确认」标注,汇总于 §13.2。

### 0.4 与既有调研文档的关系

`docs/` 下三份竞品分析(2026-09 快照)覆盖重量级项目(HedgeDoc/Etherpad/SiYuan/Memos);GitHub 实地调研补充了同量级直接竞品(DumbPad/flatnotes/Papyra)。两者结论互补、无冲突——前者支撑了 v1 的「快照 + 软删」主干,后者补足了直达/搜索/预览的产品形态细节。

---

## 1. 背景与目标

### 1.1 为什么做

当前公网部署已具备写权限门控、whisper 级访问控制、备份恢复演练,但**正文历史上没有任何可恢复点**:

- `pads` 表只有单行 `text` + `text_version`,版本值原子递增(`src/db/pads.ts:81-83`),**只记数字、不留旧文**(`src/db/sqlite.ts:11-19` 无 `deleted_at`/`revisions` 列)
- `deletePad()` 是硬删:清 token → 删文件 DB 行 → `store.removePad()` → 异步 unlink 磁盘(`src/services/padService.ts:389-424`)
- 前端 `dropPadState()` 同步清掉内存 shadow、离线队列与 localStorage(`public/js/core.js:60-66`),删完无痕

对 5 人分散办公的公网实例,一次误删或一次错误覆盖就是**永久数据丢失**。`scripts/backup.sh` 是全库快照,只能恢复到上一个备份点,粒度太粗。

### 1.2 借鉴了什么

| 来源 | 做法 | 本项目取舍 |
|---|---|---|
| Etherpad(`competitive-analysis.md:77`) | 服务端保存 revision 历史,客户端基于旧版本变换 | 借鉴"服务端留快照",不引入 changeset rebase |
| HedgeDoc(`competitive-analysis-code-level.md:28`) | 全量 content + 相邻 patch + state vector | 只取全量快照,省掉 patch 链复杂度 |
| HedgeDoc revisions | 可按时间点回看 | 借鉴 UI 形态(版本列表 + 时间 + 作者) |
| SiYuan / Memos(`oss-gap-analysis.md:233-234`) | 回收站软删 + 30 天保留 | 直接采纳 |
| DumbPad(v2,GitHub 实地调研) | URL 直达记事本(`?id=`)+ 浏览器前进后退导航 | 借鉴导航形态;因本项目为纯静态托管,改 hash 路由(AD8) |
| DumbPad(v2) | fuse.js 客户端 fuzzy 搜索 | 借鉴"模糊命中"诉求;因需全量正文进前端,改用 FTS5 前缀匹配(AD9) |
| DumbPad / flatnotes(v2) | 修订/历史内容可回看 | 采纳为 R2 增强:单条快照正文预览端点(AD10) |
| flatnotes(★3284,v2) | 无库纯文件、极简自托管大受欢迎 | 验证"零依赖自托管"路线的市场需求,不改本项目 SQLite 选型 |
| Papyra(★153,2026-06 新,v2) | 实时协同 + SQLite + 单容器 | 同期直接竞品印证方向;其加密锁定笔记列为观察项,不入本文 scope |

### 1.3 成功标准(可量化)

| 指标 | 目标 |
|---|---|
| 回滚粒度 | 可回到任意已保存快照;快照间隔默认 ≤ 5 min;回滚前当前状态强制留存 |
| 误删恢复 | 软删后 `TRASH_TTL_DAYS`(默认 30)天内可原样恢复:正文、`textVersion`、附件引用、密码保护全部保留 |
| 搜索泄露 | 软删 Pad 的内容在 `/api/search`、`/api/state`、FTS 索引中**零可见**(重启后亦然) |
| 存储上界 | 快照总量 ≤ `MAX_PADS` × (`MAX_REVISIONS_PER_PAD` + 2) × 100KB ≈ **260 MB**,超出后按上限淘汰 |
| 安全 | 新增 3 条 HTTP 写路径全部过 `requireWriteAccess`;gated 模式无 grant 一律 403 |
| URL 直达(v2) | `#/pad/<id>` 刷新后直达同一 Pad;前进/后退在 Pad 间导航;空 hash 保持现行为 |
| 模糊搜索(v2) | 前缀 token(≥2 字符)模糊命中;纯数字 `q` 命中 pad id 时首位返回;权限过滤与精确搜索完全一致 |
| 快照预览(v2) | 管理者可预览任意快照全文;非管理者 403;加锁 Pad 无有效 token 403 |
| 回归 | 全量测试当前基线 116/116(`CHANGELOG.md` v1.2.4 与 `.ai-memory/20260906/daily.md`,`AGENTS.md` 的 111 为陈旧数字)不下降,新增用例全绿 |

---

## 2. 范围

### 2.1 In scope

- `pad_revisions` 表与写路径快照生成(节流 + 强制)
- `pads.deleted_at` 软删列与全部读取路径过滤
- 修订列表 / 回滚 / 回收站列表 / 恢复 / 永久删除(5 个 HTTP 端点)
- 定时清理(软删超期、快照超限)
- 前端:Pad 右键菜单改"移到回收站"、修订历史弹窗、回收站面板
- (v2)hash 路由与 Pad 直达、回收站直达(R7)
- (v2)`/api/search` 前缀模糊 + pad id 命中(R8)
- (v2)单条快照正文预览端点与 UI(R2 增强)
- 测试、文档(`README.md`、`AGENTS.md`、`CHANGELOG.md`、`.env.example`)

### 2.2 Out of scope

- **逐击键历史**:回滚只能到快照点,不保存每个 operationId
- **CRDT / changeset rebase**:见 `docs/competitive-analysis.md` P2-6,独立预研
- **文件级回收站**:附件已有 TTL + 引用保护(`padFileRefs.ts`),本次只做 Pad 级
- **跨设备历史同步**:快照存服务端 SQLite,前端按需拉取,不做本地镜像
- **加密快照**:与现有 Pad 密码模型一致——`X-Pad-Token` header 门禁,不做 E2EE(见竞品分析 CryptPad 取舍)
- **审计日志表**:作者信息落在 `revision.author_code`,不新建独立 audit 表
- (v2)**修订间 diff 视图**:本次只做只读快照预览,diff 为 MAY 后续增强(AD10,⚠️ 待确认 #1)
- (v2)**PWA / Service Worker**(DumbPad 有,登记 §2.4)
- (v2)**认证失败锁定**(对标 DumbPad PIN 防爆破;CoMark 已有 cookie 身份 + gated 模式,登记 §2.4)

### 2.3 明确不做

- 不把 `deleted_at` 的 Pad 从 `pads` 表物理移动/复制到别表(保持 id、版本、外键引用不变)
- 不在软删时清 `pad_file_refs`(见决策 AD4)
- 不改 `diff-match-patch` 协同协议、不动 `baseVersion` 强制校验
- (v2)hash 路由不改变 WS 协议:`?pad=` query 参数、关闭码、帧类型全部维持

### 2.4 范围外建议登记(v2 新增)

GitHub 调研中与本特性正交、但值得后续跟进的项:

| 建议 | 来源 | 建议去向 |
|---|---|---|
| PWA + Service Worker 自动缓存更新 | DumbPad | 独立预研(涉及 manifest、CSP/CACHE 策略) |
| 认证失败锁定(5 次失败锁 15 分钟、constant-time 比较) | DumbPad PIN 机制 | 身份体系安全加固,另立文档(⚠️ 待确认 #2) |
| Docker 非 root 运行(UID 1000)+ 卷权限匹配 | DumbPad | `docs/DEPLOYMENT.md` |
| GitHub 风格 alert 块 / fenced code 语法高亮 | DumbPad | 编辑器渲染增强 backlog,与本特性无关 |

---

## 3. 现状与接缝(代码证据)

| 现状 | 证据 | 对本次的影响 |
|---|---|---|
| `pads` 表无软删列 | `src/db/sqlite.ts:11-19` | 需 `ensureColumn('pads','deleted_at','INTEGER')`(机制见 `sqlite.ts:123-128`) |
| 迁移是幂等 DDL,无版本表 | `src/db/migrate.ts:6-25`、`src/db/sqlite.ts:133-162` | 新表用 `CREATE TABLE IF NOT EXISTS`,加列用 `ensureColumn`,启动重复执行安全 |
| FTS 触发器 3 个:`pad_ai`/`pad_ad`/`pad_frd` | `src/db/sqlite.ts:103-115` | `pad_ad` 只在物理 DELETE 触发;**软删必须显式删 FTS 行**,否则搜索泄露 |
| 启动全量重建搜索索引 | `src/db/sqlite.ts:172-180` | `reconcileSearchIndex()` 必须补 `WHERE deleted_at IS NULL`,否则重启把软删内容重新索引 |
| 版本原子递增 + bodyCache | `src/db/pads.ts:75-92`(`UPDATE ... text_version = text_version + 1 ... RETURNING`) | 快照写入放在 `padService` 层,复用现有 `updateText`/`applyPatch` 返回值 |
| `baseVersion` 在两条写路径强制 | `src/services/padService.ts:207-212`、`277-305` | 回滚必须带当前 `textVersion` 调用 `updateText`,天然复用条件更新与广播 |
| `deletePad` 硬删、允许零 Pad | `src/services/padService.ts:389-424`(L397-398 注释明确) | 改软删时不引入"最后一个 Pad"服务端阻断 |
| 前端有纯客户端"最后 Pad"保护 | `public/js/pads.js:201-205` | 与服务端不一致,本次移除硬阻断(见 M4) |
| `DataStore` 是统一接口 | `src/types.ts:284-339` | 新增 revision/trash 方法须扩接口,禁止 route 直连 db(`AGENTS.md` 约束) |
| `WsMessage` 有 13 类联合 | `src/types.ts:195-208` | `pad-deleted` 帧仅 `{type,padId}`;恢复需新增 `pad-restored` 或复用 `pad-created`(见 AD5) |
| 写路径锁定 11 HTTP + 1 WS | `src/middlewares/writeAccess.ts:19-34`、`tests/write-access.test.js:68-94` | 新增 3 条写路径必须补进门控清单(见 §8.2) |
| 测试 harness 统一 | `tests/helpers.js:71-119`(`spawnServer` 随机端口 + 临时 DATA_DIR) | 新测试复用 `spawnServer`/`stopServer`,不复制 spawn 块 |
| 弹窗机制已收口 | `public/js/modal-manager.js:62-97`、`public/js/modals.js:135-153` | 新弹窗走 `openModal()` + `withPending()`,遵守焦点陷阱 |
| (v2)搜索已实现服务端 FTS5 + 逐结果权限过滤 | `src/app.ts:122-164`(`searchPads` + `canAccessPad` + unlock token 门禁) | R8 前缀匹配复用该 handler 与权限链,只改 token 构造;**禁止**把正文搬到客户端做 fuzzy |
| (v2)前端无任何路由,纯静态托管 | `public/js/ws.js:108` 仅 `?pad=` query,无 hash/pushState(已核实) | R7 hash 路由为纯前端增量,不涉服务端 |
| (v2)CSP 已收紧 `script-src 'self'` | `src/app.ts:26-44` | 禁止引入 CDN 脚本(含 fuse.js);vendor 本地化需走既有 SRI 流程 |

---

## 4. 需求规格(行为契约)

> RFC 2119:MUST / SHALL 为硬要求,SHOULD 为建议,MAY 为可选。

### ADDED Requirements

#### R1 — 修订快照生成

系统 SHALL 在每次正文成功写入后按节流策略保存一份完整正文快照。

- **Scenario: 首版锚点**
  - GIVEN 新建 Pad,正文为空,`textVersion = 0`
  - WHEN `createPad` 成功
  - THEN 存在一条 `revision`,`textVersion = 0`,正文为空
- **Scenario: 节流窗口内不重复落盘**
  - GIVEN 某 Pad 最近一次快照在 10 秒前,版本差 3
  - WHEN 一次 patch 写入成功
  - THEN 不新增 revision
- **Scenario: 跨阈值触发**
  - GIVEN 最近快照在 6 分钟前(> `REVISION_SNAPSHOT_INTERVAL_MS`)
  - WHEN 一次 patch 写入成功
  - THEN 新增 revision,正文为该次写入后的完整正文,`author_code` 为当前用户 code(匿名则 NULL)
- **Scenario: 大版本差强制触发**
  - GIVEN 距上次快照 1 分钟,但 `textVersion - lastSnapshotVersion ≥ REVISION_MAX_VERSION_GAP`
  - WHEN 一次 patch 写入成功
  - THEN 新增 revision
- **Scenario: 快照上限淘汰**
  - GIVEN 某 Pad 已有 `MAX_REVISIONS_PER_PAD` 条快照
  - WHEN 新增一条快照
  - THEN 删除最早的一条,保留最新一条与首版锚点,总数不超限

#### R2 — 修订列表

系统 SHALL 向 Pad 管理者返回该 Pad 的快照元数据列表,不含正文。

- **Scenario: 列表字段**
  - GIVEN 用户是 Pad owner
  - WHEN `GET /api/pads/:id/revisions`
  - THEN 返回 200,每条含 `{id, textVersion, createdAt, authorCode, authorName, charCount}`,**不含 `text`**
- **Scenario: 非管理者被拒**
  - GIVEN 用户是受邀成员(非 owner/creator/admin)
  - WHEN 同上请求
  - THEN 返回 403 `Access denied`
- **Scenario: 加锁 Pad**
  - GIVEN Pad 有密码
  - WHEN 请求未带有效 `X-Pad-Token`
  - THEN 返回 403(复用 `requirePadUnlock`)
- **Scenario: 快照正文预览(v2 新增)**
  - GIVEN 用户是 Pad 管理者,且已通过解锁校验
  - WHEN `GET /api/pads/:id/revisions/:rid`
  - THEN 返回 200 `{ id, textVersion, createdAt, authorCode, authorName, charCount, text }`,`text` 为快照全文
  - 目标 revision 不属于该 Pad 时返回 404 `revision-not-found`

#### R3 — 回滚

系统 SHALL 允许 Pad 管理者把正文恢复到指定快照,且回滚本身可撤销。

- **Scenario: 回滚前留有恢复点**
  - GIVEN 当前正文为 C,版本 42,快照 S 版本 30
  - WHEN 请求回滚到 S
  - THEN 先写入一条正文=C、版本=42 的强制快照,再执行回滚
- **Scenario: 回滚走正常版本协议**
  - GIVEN 同上
  - WHEN 回滚执行
  - THEN `text_version` 变为 43,广播 `text-update`(含完整新正文与版本 43),所有在线客户端同步
- **Scenario: 并发保护**
  - GIVEN 请求携带的 `baseVersion` 与当前 `textVersion` 不符
  - WHEN 回滚请求到达
  - THEN 返回 409 `conflict`,不改动正文、不写快照
- **Scenario: 写权限门控**
  - GIVEN `WRITE_ACCESS_MODE=gated`,用户无 grant
  - WHEN 发起回滚
  - THEN 返回 403 `WRITE_REQUIRED`
- **Scenario: 回滚后的快照**
  - GIVEN 回滚成功
  - WHEN 立即查询修订列表
  - THEN 可见"回滚前状态"快照;后续编辑按 R1 节流策略继续落快照

#### R4 — 软删除

系统 SHALL 把 `DELETE /api/pads/:id` 的语义从物理删除改为软删除。

- **Scenario: 软删可见性**
  - GIVEN Pad P 活跃,有正文与 FTS 行
  - WHEN owner 执行 `DELETE /api/pads/:id`
  - THEN `pads.deleted_at` 置为当前时间戳;`pad_search` 对应行被删除;Pad 不出现在 `/api/state`
- **Scenario: 搜索零泄露**
  - GIVEN Pad P 已软删,正文含敏感词 "secret"
  - WHEN 以 "secret" 调用 `/api/search`,随后重启服务再次调用
  - THEN 两次均不返回 P 的内容
- **Scenario: 附件冻结**
  - GIVEN P 正文引用 `files/abc`,`pad_file_refs` 有该边
  - WHEN P 被软删,且超过 `FILE_TTL_HOURS`
  - THEN 边仍在,`abc` 不被 TTL 回收;磁盘文件仍在
- **Scenario: 在线客户端**
  - GIVEN 有客户端连接 P
  - WHEN P 被软删
  - THEN 服务端通过 `safeClose(ws, 4404, 'Pad deleted')` 断开这些连接,并广播 `pad-deleted`
- **Scenario: 最终快照**
  - GIVEN P 被软删
  - WHEN 软删事务完成
  - THEN 存在一条包含 P 删除前最终正文的强制快照

#### R5 — 回收站

系统 SHALL 提供回收站列表、恢复与永久删除。

- **Scenario: 列表可见范围**
  - GIVEN 用户 A 软删了自己的 Pad,用户 B 软删了 B 的 Pad
  - WHEN A 请求 `GET /api/trash`
  - THEN 只返回 A 可管理的软删 Pad,每条含 `deletedAt` 与 `expiresAt`
- **Scenario: 恢复完整性**
  - GIVEN Pad P 软删 3 天后,正文、版本、附件引用、密码均未变
  - WHEN owner 请求 `POST /api/trash/:id/restore`
  - THEN `deleted_at = NULL`,`/api/state` 重新可见,`textVersion` 未重置,FTS 行重建,附件立即可访问
- **Scenario: 恢复冲突**
  - GIVEN 传入的 pad id 从未软删(仍活跃)
  - WHEN 请求恢复
  - THEN 返回 409 `not-in-trash`
- **Scenario: 永久删除**
  - GIVEN P 在回收站
  - WHEN owner 请求 `DELETE /api/trash/:id`
  - THEN 物理删行、清 FTS(触发器 `pad_ad`)、清 `pad_file_refs`(触发器 `pad_frd`)、清快照、异步 unlink 附件磁盘文件
- **Scenario: 权限**
  - GIVEN 非 owner 用户
  - WHEN 请求恢复或永久删除他人的软删 Pad
  - THEN 返回 403

#### R6 — 自动清理

系统 SHALL 定期清理超期软删 Pad 与超限快照,且清理不阻塞事件循环。

- **Scenario: 超期清理**
  - GIVEN Pad P 的 `deleted_at` 距今 > `TRASH_TTL_DAYS`
  - WHEN 清理任务运行
  - THEN P 走与 R5"永久删除"相同的物理清理路径
- **Scenario: 可配置**
  - GIVEN `TRASH_TTL_DAYS=7`
  - WHEN 清理任务运行
  - THEN 软删 8 天的 Pad 被清理,6 天的保留
- **Scenario: 清理不阻塞**
  - GIVEN 回收站有 N 个超期 Pad
  - WHEN 清理执行
  - THEN 磁盘 unlink 走 `fs.promises`,全部 DB 操作在单个事务内同步完成

#### R7 — URL 直达与 hash 路由(v2 新增)

系统 SHALL 支持 `#/pad/<id>` 形式的 URL 直达,并让浏览器前进/后退可在 Pad 间导航。

- **Scenario: 刷新直达**
  - GIVEN 用户正在编辑 id=5 的 Pad,地址栏为 `#/pad/5`
  - WHEN 用户刷新页面
  - THEN 应用加载后自动切换到 id=5 的 Pad(而非默认 Pad)
- **Scenario: 切 Pad 写历史**
  - GIVEN 当前在 `#/pad/5`
  - WHEN 用户点击切换到 id=8 的 Pad
  - THEN 地址栏变为 `#/pad/8`,浏览器历史栈新增一条记录
- **Scenario: 后退导航**
  - GIVEN 历史栈为 `#/pad/5` → `#/pad/8`
  - WHEN 用户按浏览器后退
  - THEN 应用切换回 id=5,不新增历史记录
- **Scenario: 回收站直达**
  - GIVEN 地址栏为 `#/trash`
  - WHEN 页面加载
  - THEN 直接打开回收站面板
- **Scenario: 非法 hash 容错**
  - GIVEN 地址栏为 `#/pad/abc` 或 `#/pad/999`(id 不存在或无权访问)
  - WHEN 页面加载
  - THEN 忽略该 hash,回退到默认行为(默认 Pad 列表),不报错、不空白
- **Scenario: 空 hash 兼容**
  - GIVEN 地址栏无 hash(旧书签/旧链接)
  - WHEN 页面加载
  - THEN 行为与当前版本完全一致(向后兼容)

#### R8 — 搜索前缀模糊与 pad id 命中(v2 新增)

系统 SHALL 在 `/api/search` 中支持 FTS5 前缀 token 模糊匹配,且纯数字查询命中 pad id 时置顶返回。

- **Scenario: 前缀模糊命中**
  - GIVEN Pad 正文包含 "architecture"
  - WHEN `q=arch`
  - THEN 该 Pad 出现在结果中(FTS5 `arch*` 前缀匹配)
- **Scenario: CJK 逐字前缀**
  - GIVEN Pad 正文包含 "架构设计"
  - WHEN `q=架构`
  - THEN 该 Pad 出现在结果中(unicode61 分词下 CJK 以字符为 token,前缀匹配生效)
- **Scenario: pad id 精确命中**
  - GIVEN 存在 id=12 的活跃 Pad 且当前用户可访问
  - WHEN `q=12`
  - THEN 结果首位是 `{id:12, kind:'pad-id'}`,其后为常规 FTS 结果
- **Scenario: 权限一致性**
  - GIVEN 前缀 token 模糊查询命中了软删 Pad 或无权 Pad
  - WHEN 逐结果过滤执行后
  - THEN 最终结果与精确搜索的过滤规则完全一致(软删零泄露、加锁 Pad 无 token 不出正文)
- **Scenario: 多词窄化语义保留**
  - GIVEN `q="架构 设计"`
  - WHEN 查询执行
  - THEN 每个词均按前缀匹配,词间仍为 AND 语义(现行为保留)

### MODIFIED Requirements

#### M1 — 读取路径过滤软删

The system MUST 从所有面向用户的 Pad 列表、详情、搜索结果中排除 `deleted_at IS NOT NULL` 的 Pad。

- **Scenario: state 与搜索**
  - GIVEN 一个活跃 Pad 与一个软删 Pad
  - WHEN 调用 `/api/state` 与 `/api/search`
  - THEN 两者均只含活跃 Pad
- **Scenario: 直接访问软删 Pad**
  - GIVEN 用户知道软删 Pad 的 id
  - WHEN 调用 `GET /api/pads/:id` 或 WS 连接 `?pad=<id>`
  - THEN 分别返回 404 / 4404 `Pad not found or trashed`

#### M2 — 写路径门控清单扩展

The system MUST 把新增的 3 条 HTTP 写路径纳入 `requireWriteAccess` 覆盖。

- **Scenario: gated 模式全覆盖**
  - GIVEN `WRITE_ACCESS_MODE=gated`,用户无 grant
  - WHEN 依次调用回滚、恢复、永久删除
  - THEN 三者均返回 403 `WRITE_REQUIRED`

#### M3 — 文档同步

The system MUST 在 `README.md` / `AGENTS.md` / `.env.example` / `CHANGELOG.md` 中记录新端点、新环境变量与新约束。

### 模糊词验收口径

| 模糊词 | 量化口径 |
|---|---|
| "可恢复" | 正文 SHA256 一致、`textVersion` 相等、附件引用可下载、`hasPassword` 不变 |
| "节流" | 距上次快照 ≥ 300000ms **或** 版本差 ≥ 50,满足任一即落盘 |
| "存储可控" | 每 Pad ≤ `MAX_REVISIONS_PER_PAD + 2` 条,总上界见 §1.3 |
| "不阻塞" | 清理路径无 `unlinkSync`/`readFileSync`;磁盘操作全部 `fs.promises` |
| (v2)"直达" | 刷新后 `state.currentPadId` 等于 hash 中的 pad id;非法 id 回退默认且无 console error |
| (v2)"权限一致" | 同一查询在模糊/精确模式下,对软删、无权、加锁 Pad 的过滤结果逐条相同 |

---

## 5. 技术方案

### 5.1 数据模型

```sql
-- 新增到 SCHEMA(src/db/sqlite.ts)
ALTER TABLE pads ADD COLUMN deleted_at INTEGER;  -- 经 ensureColumn,NULL = 活跃

CREATE TABLE IF NOT EXISTS pad_revisions (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  pad_id        INTEGER NOT NULL REFERENCES pads(id) ON DELETE CASCADE,
  text          TEXT NOT NULL,
  text_version  INTEGER NOT NULL,
  author_code   TEXT,
  created_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_pad_revisions_pad_version
  ON pad_revisions(pad_id, text_version DESC);

ALTER TABLE pads ADD COLUMN last_revision_at INTEGER;  -- 节流用,经 ensureColumn
ALTER TABLE pads ADD COLUMN last_revision_version INTEGER;  -- 版本差用,默认 0
```

> `last_revision_at` / `last_revision_version` 放在 `pads` 行上而非另开状态表:版本判断在每次写入的热路径上,多一次索引查询不如读同一行 meta(已有 `findPadMetaById`,`src/db/pads.ts:44-47`)。

### 5.2 快照策略

```
写入成功(applyPatch / updateText)
  └─ versionService.maybeSnapshot(pad, authorCode)
       ├─ 读取 pad.lastRevisionAt / lastRevisionVersion(来自 meta 行)
       ├─ 若 (now - lastRevisionAt >= INTERVAL) OR (textVersion - lastRevisionVersion >= GAP)
       │    ├─ INSERT pad_revisions(text, text_version, author_code, created_at)
       │    ├─ UPDATE pads SET last_revision_at=?, last_revision_version=? WHERE id=?
       │    └─ pruneOldRevisions(padId)  -- 保留最新 + 首版锚点
       └─ 否则跳过

强制快照(回滚前、软删前):
  └─ versionService.forceSnapshot(pad, authorCode)  -- 无条件写一条,再 prune
```

**节流参数**:`REVISION_SNAPSHOT_INTERVAL_MS=300000`(5 min)、`REVISION_MAX_VERSION_GAP=50`、`MAX_REVISIONS_PER_PAD=50`。

### 5.3 软删除语义

| 资源 | 软删时 | 恢复时 | 永久删除时 |
|---|---|---|---|
| `pads` 行 | `deleted_at = now` | `deleted_at = NULL` | DELETE |
| `pad_search` | **显式 DELETE 行**(触发器不覆盖软删) | 调用 `writeSearchEntries()` 重建 | `pad_ad` 触发器 |
| `pad_file_refs` | **保留**(有意) | 无需动作 | `pad_frd` 触发器 |
| 附件磁盘文件 | 保留 | 保留 | `fs.promises.unlink` |
| `pad_revisions` | 保留 + 强制末版快照 | 保留 | `ON DELETE CASCADE` |
| unlock tokens | 清除(恢复后需重新解锁) | — | — |
| WS 连接 | `safeClose(4404)` | — | — |

**关键**:`reconcileSearchIndex()` 的 `INSERT SELECT` 必须加 `WHERE deleted_at IS NULL`,否则一次重启就让软删内容重新出现在搜索中(这是一个静默的数据泄露回归点,必须有测试钉住)。

### 5.4 回滚流程

```
POST /api/pads/:id/revisions/:rid/restore  { baseVersion }
  │
  ├─ checkOrigin + requireWriteAccess + requirePadUnlock
  ├─ canManagePad(userId, isAdmin, pad) 否则 403
  ├─ 取出目标 revision(不存在 → 404)
  ├─ forceSnapshot(currentPad, userId)      ← 回滚前留恢复点
  ├─ updateText(userId, padId, revision.text, excludeWs, baseVersion)
  │    └─ 409 时不写任何快照、不改正文(先检查后强制快照)
  ├─ forceSnapshot(updatedPad, userId)      ← 回滚后状态也可回看
  └─ 返回 { ok:true, textVersion: updated.textVersion }
```

> 顺序要点:**先做条件版本校验,再写快照**。`updateText` 内部校验失败时返回 `{ok:false, conflict:true}`,此时不得已经写入"回滚前快照"之外的东西——把 forceSnapshot 放在 `updateText` 成功分支之后、或复用同一事务,避免冲突请求污染历史。实现时以"冲突请求零副作用"为验收条件。

### 5.5 API 设计

| 方法 / 路径 | 中间件链 | 说明 |
|---|---|---|
| `GET  /api/pads/:id/revisions` | `padUnlock` + `canManagePad` | 修订元数据列表(无正文) |
| `GET  /api/pads/:id/revisions/:rid` | `padUnlock` + `canManagePad` | **(v2)** 单条快照全文预览(只读,非写路径) |
| `POST /api/pads/:id/revisions/:rid/restore` | `writeLimiter, checkOrigin, writeGate, padUnlock, validate(RestoreSchema)` | 回滚(**新写路径**) |
| `GET  /api/trash` | `authenticate` | 可见的软删 Pad 列表 |
| `POST /api/trash/:id/restore` | `writeLimiter, checkOrigin, writeGate` | 恢复(**新写路径**) |
| `DELETE /api/trash/:id` | `checkOrigin, writeGate` | 永久删除(**新写路径**) |
| `DELETE /api/pads/:id` | `checkOrigin, writeGate`(不变) | 语义由硬删改为软删 |
| `GET  /api/search` | (现有 handler 内改造) | **(v2)** 前缀 token + pad id 命中,权限链不变 |

**响应体约定**:

```jsonc
// GET /api/pads/:id/revisions
[{ "id": 7, "textVersion": 30, "createdAt": 1784000000000,
   "authorCode": "u_abc", "authorName": "小张", "charCount": 1520 }]

// GET /api/pads/:id/revisions/:rid  (v2)
{ "id": 7, "textVersion": 30, "createdAt": 1784000000000,
  "authorCode": "u_abc", "authorName": "小张", "charCount": 1520, "text": "…" }

// GET /api/trash
[{ "id": 12, "createdAt": 1783000000000, "deletedAt": 1783900000000,
   "expiresAt": 1786399999000, "hasPassword": false, "charCount": 830 }]

// GET /api/search (v2,示例)
{ "results": [
  { "id": 12, "kind": "pad-id" },
  { "id": 5, "content": "...", "snippet": "<mark>arch</mark>itecture ..." } ] }
```

**错误码**:`400 not-in-trash`、`404 revision-not-found`、`409 conflict`、`403 WRITE_REQUIRED / Access denied`。

### 5.6 WS 协议

- `pad-deleted`(已有,`{type,padId}`):软删时继续广播,语义改为"从列表移除"
- 新增 `pad-restored`:`{type:'pad-restored', pad: PadMeta}`,恢复时 `broadcast.toAll`,客户端 `refreshPads()` 并把该 Pad 加入可见列表
- 关闭码 **4404** 复用:`Pad deleted`/`Pad trashed` 均关闭;不引入新关闭码

### 5.7 前端交互

| 文件 | 改动 |
|---|---|
| `public/js/pads.js` | `showDeletePadMenu()` 文案改"移到回收站",去掉 L202-205 的硬阻断;确认弹窗说明"30 天内可在回收站恢复" |
| `public/js/pads.js` | 右键/长按菜单增加"历史版本"项 → `showRevisionModal(padId)` |
| `public/js/modals.js` | 新增 `showRevisionModal` / `showTrashModal`,走 `openModal()` + `withPending()` |
| `public/index.html` | 新增 revision-modal、trash-modal 两个弹窗 DOM;头部加"回收站"入口 |
| `public/js/server.js` | 新增 `listRevisions` / `getRevision` / `restoreRevision` / `listTrash` / `restoreTrashPad` / `purgeTrashPad` |
| `public/js/history.js`(新) | 修订列表渲染 + 快照预览 + 恢复确认;回收站列表 + 恢复/永久删除 |
| `public/js/core.js` | **不改 state 形状**:历史与回收站数据按需拉取,用完即弃(遵守 `AGENTS.md` 的 state 约束) |

**交互细节**:回滚成功后调用 `loadPadContent()` 重拉正文,并提示"已回到版本 N,当前状态已存为快照";回收站恢复后 `refreshPads()` + `connectWS()`。

### 5.8 hash 路由方案(v2 新增,R7)

纯前端实现,零服务端改动、零新依赖:

```
src? 不 —— 全部在 public/js/ 下新增 router.js:

public/js/router.js(新)
  ├─ parseHash(): '' | { view:'pad', padId } | { view:'trash' }
  │    /^#\/pad\/(\d+)$/ 与 /^#\/trash$/
  ├─ applyRoute(route): pad → switchPad(id)(幂等);trash → openTrashModal()
  │    id 不存在/无权 → 回退默认并清 hash(不报错)
  ├─ switchPad 钩子:成功切换后 location.hash = `#/pad/${id}`
  │    (replace 还是 push 见下方策略)
  └─ window.addEventListener('hashchange', applyRoute)
```

**push/replace 策略**(关键决策,决定前进/后退是否可用):

- 用户**主动切换** Pad(点击列表项)→ `history.pushState` 语义的 `location.hash` 赋值(新增历史记录)
- `hashchange` 由前进/后退触发 → 只 `switchPad`,**不再写 hash**(避免循环与栈污染)
- 实现:一个 `suppressHashSync` 标志,`applyRoute` 执行期间置位,switchPad 的 hash 写入检查该标志

**与现有初始化的接缝**:`core.js` 的 init 流程在拿到 `/api/state` 后调用 `router.applyRoute(parseHash())`,无 hash 时保持现状(默认 Pad 逻辑不变)。

### 5.9 搜索前缀模糊方案(v2 新增,R8)

改造点集中在 `src/app.ts:122-164` 的 `/api/search` handler 内,权限链一行不动:

```ts
// 现状:tokens = 每词加双引号 → 短语精确匹配
// 改为:每词 "tok*"(FTS5 前缀语法)
const tokens = raw
  .split(/\s+/)
  .filter((t) => t.length >= 2)          // <2 字符的词跳过前缀化(避免单字母命中过宽)
  .map((t) => `"${t.replace(/"/g, '""')}*`)
  .join(' AND ');

// pad id 命中:q 为纯数字时,db.pads.findByIdMeta(Number(raw)) 命中且用户可访问
// → 结果头部插入 { id, kind:'pad-id' }
```

**取舍说明**:
- FTS5 默认 unicode61 分词器对 CJK 逐字成 token,`"架构"*` 可命中"架构设计"——**无需**引入 ICU/trigram 分词器(避免重建索引与二进制依赖);
- 纯精确匹配仍是子集(完整词即前缀全命中),不会出现"以前能搜到、现在搜不到"的回归;
- 多词 AND 语义保留(与现行为一致)。

### 5.10 配置

| 环境变量 | 默认 | 说明 |
|---|---|---|
| `TRASH_TTL_DAYS` | `30` | 软删保留天数 |
| `REVISION_SNAPSHOT_INTERVAL_MS` | `300000` | 快照最小时间间隔 |
| `REVISION_MAX_VERSION_GAP` | `50` | 触发快照的版本差阈值 |
| `MAX_REVISIONS_PER_PAD` | `50` | 每 Pad 快照上限 |

全部在 `src/config.ts` 解析(禁止 route 里直读 `process.env`),同步写入 `.env.example` 与 `README.md` 环境变量表。

### 5.11 文件改动清单

**新增**
- `src/services/versionService.ts` — 快照生成 / 淘汰 / 回滚协调
- `src/routes/trash.ts` — 回收站 3 个端点
- `src/db/revisions.ts` — 快照 CRUD
- `public/js/history.js` — 修订 / 回收站 UI
- `public/js/router.js` — hash 路由(v2)
- `tests/revision.test.js`、`tests/trash.test.js`

**修改**
- `src/db/sqlite.ts`(schema + `reconcileSearchIndex` 过滤)
- `src/db/pads.ts`(`deleted_at` 过滤、`findAllMeta`、`searchPads`、meta 列扩展)
- `src/db/store.ts` / `src/store/index.ts`(DataStore 实现)
- `src/types.ts`(`Pad`、`PadRevision`、`DataStore`、`WsMessage`)
- `src/services/padService.ts`(`deletePad` 改软删、`restoreTrash`、`purgeTrash`)
- `src/routes/pads.ts`(新增 revisions 3 个端点)
- `src/routes/index.ts`(挂载 trash router)
- `src/ws/index.ts`(`pad-restored` 广播与软删关闭)
- `src/app.ts`(`/api/search` 前缀模糊 + pad id 命中,v2)
- `src/config.ts`、`.env.example`
- `public/js/{pads,modals,server,core}.js`、`public/index.html`
- `README.md`、`AGENTS.md`、`CHANGELOG.md`
- `tests/write-access.test.js`(写路径清单 11 → 14)
- `tests/smoke.test.js`(搜索软删泄露回归 + 前缀模糊回归,v2)

---

## 6. 架构决策

| ID | 决策 | 理由 | 反选方案与否决理由 | 接受的代价 | Revisit 条件 |
|---|---|---|---|---|---|
| AD1 | 全量快照 + 节流,不存 patch 链 | 回滚 O(1)、实现可控、与现有 bodyCache 同构 | **patch 链**:省空间但回滚需重放、与 `operationId` 去重和 `baseVersion` 校验耦合,复杂度高;**每击键快照**:写放大,100KB × 高频击键直接顶穿磁盘 | 只能回到快照点,最多丢失 ~5 min 中间状态 | 用户要求逐操作回溯,或快照存储逼近 260MB 上界 |
| AD2 | 节流条件"时间 OR 版本差" | 长时间低频编辑与短时间高频编辑都有恢复点 | **仅时间**:高频编辑 5 min 内丢失大量历史;**仅版本差**:低频编辑几天无快照 | 多两个 meta 列 | — |
| AD3 | 软删用 `deleted_at` 列,不移表 | 保留 id、版本、外键、`files.pad_id`,恢复零迁移 | **移到独立 trash 表**:恢复时需重插并易与 FTS/refs 失步;**打 tombstone 标记**:语义相同但列命名不清 | 所有读取路径必须记得过滤,遗漏即泄露 | 改为独立存储引擎时 |
| AD4 | 软删**不清** `pad_file_refs` | 附件随 Pad 一起冻结,恢复后引用必须立即可用;硬删时触发器自然清边 | **软删时清边**:TTL 会在 72h 后回收附件,恢复后正文破图 | 软删期间这些附件占用配额(按 owner 计),不参与 TTL | 回收站期间需要释放配额时 |
| AD5 | 新增 `pad-restored` 帧,不复用 `pad-created` | 客户端可区分"新建"与"恢复",避免误弹新建动画 | **复用 `pad-created`**:省一个类型但语义混淆,且无法带回 `deletedAt` 前后对比 | WsMessage union +1 | — |
| AD6 | 回滚要求 `canManagePad`,非任意写权限成员 | 与设密码同级:回滚覆盖当前正文,属破坏性操作 | **任何有写权限成员可回滚**:5 人小团队虽方便,但受邀成员可覆盖 owner 内容,权限边界不清 | 受邀成员不能自行回滚,需找 owner | 团队扩大且引入细粒度角色时 |
| AD7 | 清理任务挂到现有 cleanup timer | 不新增定时器,关停顺序已有保证(`AGENTS.md` 关停契约) | **独立定时器**:需重复处理 SIGTERM 排空与 `.catch` | 清理频率与文件 TTL 相同(小时级) | 回收站条目数量大到影响单次扫描 |
| AD8(v2) | URL 直达用 hash 路由,不用 path/query 路由 | 纯前端即可,静态托管零服务端改动;旧链接(无 hash)天然兼容 | **DumbPad 式 `?id=` query**:依赖服务端重写/SPA 路由;**path 路由 `/pad/:id`**:需 Express 通配托管 public,与静态中间件冲突 | URL 不如 path 路由美观(SEO 无所谓,内网工具) | 未来引入 SSR/框架时 |
| AD9(v2) | 模糊搜索用 FTS5 前缀 token,**不引入** fuse.js 客户端 fuzzy | 复用现有服务端权限链(逐结果 `canAccessPad` + unlock token),正文不离开服务端;CSP `script-src 'self'` 下引 CDN 不可行,本地化 fuse.js 还要把全量正文灌进前端内存 | **fuse.js 客户端**:体验最像 DumbPad,但把全部 Pad 正文暴露给任意登录用户,且违反 CSP vendor 最小化原则 | 无法做"拼错容忍"级 fuzzy(编辑距离匹配);CJK 前缀已覆盖大部分场景 | 引入服务端 trigram/ICU 分词且可重建索引时 |
| AD10(v2) | 快照预览做只读端点,diff 视图为 MAY 后续项 | 回滚前"看一眼"是刚需;diff 需引入渲染库与对比算法,量级翻倍 | **一步做 diff 视图**:体验更好但拖长交付,且 diff 渲染需过 DOMPurify 白名单评审 | 用户需自行对比两个快照 | 有真实反馈需要 diff 时(⚠️ 待确认 #1) |
| AD11(v2) | hash 路由不持久化到 localStorage,URL 是唯一事实源 | 避免双状态源打架;旧书签/分享链接天然可用 | **localStorage 记住上次 Pad**:刷新回到上次而非 URL 指定,两者冲突时行为不可预期 | 每次分享需复制完整 URL(含 hash) | — |

---

## 7. 实施计划

### Wave 1 — 数据层(无 UI 依赖,可独立验证)

- [ ] 1.1 `sqlite.ts`:`pad_revisions` 表 + 索引;`ensureColumn` 加 `deleted_at` / `last_revision_at` / `last_revision_version`;`reconcileSearchIndex` 加软删过滤
- [ ] 1.2 `types.ts`:`Pad` / `PadRevision` / `DataStore` / `WsMessage` 扩展
- [ ] 1.3 `src/db/revisions.ts`:快照 INSERT / 列表 / 按 id 取 / 淘汰 / 批量删除
- [ ] 1.4 `src/db/pads.ts`:`findAllMeta` / `findById` / `searchPads` / `countPads` 软删过滤;meta 列补节流字段
- [ ] 1.5 验证:typecheck + lint + 现有全量测试(软删列默认 NULL,旧行为不变)

### Wave 2 — 服务层与 API

- [ ] 2.1 `src/services/versionService.ts`:`maybeSnapshot` / `forceSnapshot` / `prune`
- [ ] 2.2 `padService`:`applyPatch` / `updateText` 成功后挂钩快照;`deletePad` 改软删 + 末版快照 + FTS 清理 + WS 关闭
- [ ] 2.3 `padService`:新增 `restoreTrash` / `purgeTrash` / `restoreRevision` / `listTrash`
- [ ] 2.4 `src/routes/pads.ts` + 新增 `src/routes/trash.ts`:5 个端点,全部挂 `writeGate`
- [ ] 2.5 `src/ws/index.ts`:`pad-restored` 分发与软删 4404 关闭
- [ ] 2.6 `src/server.ts`:清理任务挂到现有 timer
- [ ] 2.7 `src/app.ts`:`/api/search` 前缀 token 改造 + pad id 命中(R8;纯 handler 内改动,权限链不动)(v2)
- [ ] 2.8 验证:typecheck + lint + 新写了 `--test-name-pattern` 单测跑通

### Wave 3 — 前端

- [ ] 3.1 `public/js/server.js`:5 个 API 客户端方法 + `getRevision`(v2 共 6 个)
- [ ] 3.2 `public/js/history.js`:修订列表 / 快照预览 / 回滚 / 回收站 / 恢复 / 清列表
- [ ] 3.3 `public/index.html` + `modals.js`:两个弹窗 DOM 与打开函数
- [ ] 3.4 `pads.js`:删除菜单改软删语义、新增历史入口、移除最后 Pad 硬阻断
- [ ] 3.5 `public/js/router.js` + `core.js` init 挂接:hash 路由、前进/后退、trash 直达、非法 hash 容错(R7)(v2)
- [ ] 3.6 验证:浏览器手测桌面 + 375px 移动;无 CSP 违规、无 console error;前进/后退/刷新三路径手测(v2)

### Wave 4 — 测试与文档

- [ ] 4.1 `tests/revision.test.js`(≥6 例,覆盖 R1/R2/R3)
- [ ] 4.2 `tests/trash.test.js`(≥8 例,覆盖 R4/R5/R6)
- [ ] 4.3 `tests/write-access.test.js` 写路径清单 11 → 14;`tests/smoke.test.js` 加软删搜索泄露回归 + 前缀模糊回归(v2,+2 例)
- [ ] 4.4 `README.md` / `AGENTS.md` / `CHANGELOG.md` / `.env.example` 同步
- [ ] 4.5 全量验证:`npm run typecheck && npm run lint && npm test && npm run test:e2e`

---

## 8. 测试计划

### 8.1 新增用例

| 文件 | 用例 | 覆盖 |
|---|---|---|
| `revision.test.js` | 首版锚点存在 | R1 |
| | 节流窗口内不新增,跨 5min 新增 | R1 |
| | 版本差 ≥50 触发快照 | R1 |
| | 上限淘汰且保留最新与首版 | R1 |
| | 列表无正文 + 非 owner 403 + 加锁 Pad 门禁 | R2 |
| | 回滚前强制快照 + 版本递增 + 广播 text-update | R3 |
| | 冲突回滚零副作用 + gated 403 | R3 |
| | 单条快照预览:正文返回 / 跨 Pad revision id → 404 / 非管理者 403 | R2(v2) |
| `trash.test.js` | 软删后 state/search 不可见,重启后仍不可见 | R4/M1 |
| | 软删不回收被引用附件,恢复后引用可下载 | R4/AD4 |
| | 最终快照存在 | R4 |
| | 恢复完整性(正文 SHA256 / 版本 / 密码) | R5 |
| | 恢复活跃 Pad → 409;非 owner → 403 | R5 |
| | 永久删除清 FTS / refs / revisions / 磁盘文件 | R5 |
| | 超期清理 + 可配置 TTL + 清理后进程存活 | R6 |
| `smoke.test.js` | 前缀 `arch` 命中 `architecture`;CJK `架构` 命中 `架构设计` | R8(v2) |
| | 纯数字 `q` 命中 pad id 且置顶 | R8(v2) |
| | 模糊模式下软删 Pad / 加锁 Pad 过滤结果与精确模式逐条一致 | R8/M1(v2) |
| e2e(`basic.spec.js`) | `#/pad/<id>` 刷新直达 + 前进/后退导航 + 非法 hash 容错 | R7(v2) |

### 8.2 写路径门控清单更新

`tests/write-access.test.js` 当前 11 条(`L68-94`)扩展为 14 条 HTTP:

```
原有 11 条(pads 5 / files 2 / upload / convert / invitations 2)
+ POST /api/pads/:id/revisions/:rid/restore
+ POST /api/trash/:id/restore
+ DELETE /api/trash/:id
```

WS 仍 1 条(`patch`),总锁定写路径 **14 HTTP + 1 WS = 15**。新增端点若漏挂 `requireWriteAccess`,此测试必须红灯。

> v2 说明:新增的 `GET /api/pads/:id/revisions/:rid`(快照预览)与 `GET /api/search` 改造均为**读路径**,不进写门控清单;但预览端点必须挂 `padUnlock` + `canManagePad`(R2 Scenario 已钉)。

### 8.3 回归基线

- 必须全绿:`identity.test.js`(36)、`smoke.test.js`(31)、`convert.test.js`(20)、`write-access.test.js`(9)、`security.test.js`(8)、`concurrency.test.js`(4)
- E2E 必测:创建 Pad → 编辑 → 回滚 → 恢复;软删 → 回收站恢复 → 搜索可见;`#/pad/<id>` 直达 → 刷新仍在(v2)
- 手工验证:`SIGKILL` 后重启,软删内容仍不可搜索、活跃 Pad 快照完整(对齐既有"只允许索引滞后"契约)

---

## 9. 风险与回滚

### 9.1 风险表

| 风险 | 概率 | 影响 | 缓解 |
|---|---|---|---|
| 软删 Pad 重启后被 `reconcileSearchIndex` 重新索引 | 中 | **高(数据泄露)** | `WHERE deleted_at IS NULL` + 重启后搜索回归测试钉死 |
| 新增写端点漏挂 `writeGate` | 中 | 高 | §8.2 清单测试;`AGENTS.md` 写死"无门控不得新增写端点" |
| 快照写放大拖慢每击键 | 中 | 中 | 节流 + meta 行读取(不读正文);`MAX_REVISIONS_PER_PAD` 上限 |
| 回滚与并发 patch 交错导致版本错乱 | 中 | 中 | 复用 `updateText` 的 `baseVersion` 条件更新;冲突请求零副作用 |
| 快照体积膨胀 | 低 | 中 | 100KB 正文上限已有;总上界 260MB;监控 `SUM(LENGTH(text))` |
| 清理任务阻塞事件循环 | 低 | 中 | `fs.promises.unlink`;DB 单事务;挂现有 timer |
| 软删期间附件占配额引发上传 413 | 中 | 低 | 文档显式说明;若需释放,走"永久删除" |
| (v2)前缀 token 使搜索结果集变宽、响应变慢 | 低 | 低 | bm25 排序不变;`q` 上限 200 字符已有;结果集上限沿用现状 |
| (v2)hashchange 与 switchPad 相互触发导致循环 | 中 | 低 | `suppressHashSync` 标志 + e2e 前进/后退用例钉死 |
| (v2)纯数字 `q` 的 pad id 命中泄露无权 Pad | 低 | 中 | id 命中同样过 `canAccessPad`;软删 Pad 不命中(M1 过滤) |

### 9.2 回滚方案

**代码回滚**:本功能按 Wave 拆分,Wave 1 只加列/表(NULL 默认),回滚代码后旧版本读取路径不受影响;Wave 2/3 回滚后新端点消失,软删数据仍留在 `deleted_at` 列中可手工 SQL 恢复:

```sql
UPDATE pads SET deleted_at = NULL WHERE deleted_at IS NOT NULL;
```

**不回滚的部分**:`pad_revisions` 表与 `deleted_at` 列**不做 DROP**(防止回滚后历史数据丢失)。清理任务保留但把 `TRASH_TTL_DAYS` 调大到 3650 可临时冻结清理。

**上线路径**(符合 `production-readiness` 渐进式要求):
1. 先在测试实例跑完 §8 全量
2. 生产部署后先观察 24h:监控 `pad_revisions` 行数增速、API 错误率、`/api/health/ready`
3. 确认无误后再向团队公告"回收站"功能可用

---

## 10. 验收清单(Definition of Done)

- [ ] 所有 §7 任务完成且代码已保存
- [ ] `npm run typecheck` 0 错误
- [ ] `npm test` 全绿(当前基线 116 + 新增 ≥17)
- [ ] `npm run lint` 无新警告
- [ ] `npm run test:e2e` 全绿
- [ ] gated 模式手工验证:无 grant 用户调用 3 个新写路径均 403
- [ ] 软删搜索泄露:重启前后两次验证均不可见
- [ ] `#/pad/<id>` 直达 + 前进/后退 + 刷新三路径手测通过(v2)
- [ ] 桌面 1280px + 移动 375px 双断点手测,无 CSP 违规
- [ ] `README.md` / `AGENTS.md` / `CHANGELOG.md` / `.env.example` 同步完成
- [ ] Git:新功能 MINOR 版本(v1.4.0),CHANGELOG 节 + 版本号 + 附注 tag 三者齐全(见 `AGENTS.md` Versioning & Releases)

---

## 11. 资料来源

**代码(现状证据)**
- `src/db/sqlite.ts:11-19, 84-115, 123-162, 172-180` — schema、触发器、迁移与索引重建
- `src/db/pads.ts:44-47, 75-92, 105-166, 202-246, 294-307` — meta 列、`updateText` 版本递增、FTS 节流、`searchPads`
- `src/services/padService.ts:161-275, 277-320, 389-424` — `applyPatch`、`updateText`、`deletePad` 硬删
- `src/types.ts:15-23, 94-208, 284-339` — `Pad`、`WsMessage`、`DataStore`
- `src/middlewares/writeAccess.ts:19-34`、`tests/write-access.test.js:68-94` — 写门控与 11 条写路径
- `src/app.ts:26-44, 122-164` — CSP 指令、`/api/search` 实现(v2 核实)
- `public/js/pads.js:201-232`、`public/js/core.js:60-66`、`public/js/ws.js:108` — 前端删除链路、状态清理、`?pad=` query(v2 核实无路由)
- `tests/helpers.js:71-119` — 测试 harness

**项目文档**
- `docs/competitive-analysis.md:77, 228-229, 337` — Etherpad revision、P2-1 原型
- `docs/oss-gap-analysis.md:219, 228, 233-234` — 差距与回收站建议
- `docs/competitive-analysis-code-level.md:28-40` — HedgeDoc/Etherpad 快照与 changeset 对照
- `docs/public-deployment-plan.md:108` — 公网后续项登记
- `AGENTS.md:95-154, 178-194` — 代码约定、写路径红线与 Definition of Done

**外部调研(v2)**
- DumbWareio/DumbPad(★474)— URL 直达、前进后退导航、fuse.js fuzzy、PIN 防爆破、PWA、Docker 非 root
- dullage/flatnotes(★3284)— 极简自托管路线验证
- lyfie-org/papyra(★153,2026-06)— 同期直接竞品(实时协同 + SQLite + 单容器)
- 检索方式:GitHub Search API,三轮(collaborative notepad / collaborative markdown editor websocket / self-hosted notes markdown),2026-11-20

---

## 12. 修订记录

| 版本 | 日期 | 变更 | 作者 |
|---|---|---|---|
| v1 | 2026-11-20 | 初版:R1-R6 / M1-M3 共 29 个 Scenario、AD1-AD7、Wave 1-4、测试与风险 | — |
| v2 | 2026-11-20 | 整合 GitHub 实地调研(§0):新增 R7(hash 路由直达)、R8(搜索前缀模糊 + pad id 命中)、R2 快照预览 Scenario、§3 三条新接缝证据、§5.8-5.9 方案、AD8-AD11、Wave 2.7/3.5 任务、R7/R8 测试用例与风险项;范围外建议登记 §2.4 | — |

---

## 13. 待确认事项清单

### 13.1 无未决矛盾

两处来源(v1 设计与 GitHub 调研建议)无无法调和的技术矛盾;三处形态差异(DumbPad 的 query 直达、fuse.js、query 参数直达)均以本项目架构约束为准做出替代设计(AD8/AD9),依据已记录在 §0.3。

### 13.2 待确认事项

| # | 事项 | 位置 | 建议默认值 | 待确认内容 |
|---|---|---|---|---|
| 1 | 修订间 diff 视图是否纳入本次范围 | §2.2 / AD10 | 不纳入(只做只读预览) | 若用户反馈"必须看 diff 才敢回滚",是否升为后续迭代必做项 |
| 2 | 认证失败锁定(对标 DumbPad PIN 防爆破)是否单独立项 | §2.4 | 单独立项(身份体系) | CoMark 为 cookie 身份 + gated 模式,无独立 PIN 概念;是否需要等价的登录失败锁定策略 |