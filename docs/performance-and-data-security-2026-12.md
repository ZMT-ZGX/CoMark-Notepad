# 性能与数据安全专项（2026-12）

> **v2.0.0 归档说明**：本文记录 v1.x（Node.js）时期的设计与调研过程；自 v2.0.0 起后端已由 Rust 全面重写并完整保留既定行为契约，最新架构与运维方式请参阅 [README.md](../README.md)、[AGENTS.md](../AGENTS.md) 与 [DEPLOYMENT.md](DEPLOYMENT.md)。

> **前置阅读**：[competitive-analysis.md](competitive-analysis.md)（选型对比与 §8 源码级对标）· [revision-history-and-trash.md](revision-history-and-trash.md)（与本轮一同进入 v1.4.0 的修订历史 / 回收站实现）
>
> **本文是什么**：第四轮对标 —— 这次只盯两件事：**性能**与**数据安全**。前三轮把「功能缺什么」补齐了，这一轮回答「哪里真的慢、哪里真的会丢数据或被绕过」，每条结论都落到**实测数字**或**源码行号**。
>
> **代码基线**：v1.3.0 + 工作区未提交的「修订历史 + 回收站」（138/138 集成测试通过）。
> **数据采集时间**：2026-12-04 ~ 12-05，GitHub REST API 实测 + 对标仓库稀疏浅克隆源码核对。
> **实施状态**：下文 §3–§7 是动手前写下的基线与方案（按「先文档后实施」保留原貌）；实际落地与方案的出入、前后对比数字、review 发现，统一记在 **§8**。S1–S8 全部修复，P1–P4 落地，P5 实测后否决；实施中追加 S9（依赖公告）与 S10（备份脚本在容器里跑不起来）。最终门禁：**152/152 集成测试 + 17/17 E2E**。

---

## 0. 摘要

1. **击键热路径已经很快，不需要为了性能换语言。** 新增的基准脚本 `bench/run.js` 实测：WS 单次击键往返 p50 = 0.10 ms（1KB 正文）/ 0.12 ms（10KB）/ 0.19 ms（90KB），即便在接近 10 万字符上限的正文上，p95 也只有 0.66 ms。瓶颈不在语言运行时。
2. **真正的热点是 `GET /api/state`**：1 万条文件记录时 p50 = 7.81 ms / p95 = 10.90 ms。它把**全部**文件行物化后再按权限过滤，而每个客户端在每次 Pad 事件后都会重拉它 —— 这是本轮唯一的「实测确认」的性能靶子。修后 p50 3.10 ms / p95 4.32 ms（**−60%**），响应体逐字节不变。
3. **数据安全方面找到并修复 9 个真实缺陷**（均有源码证据，并逐个对照 `git show HEAD:` 确认了出处）：7 个在已发布的版本里就存在（S1 / S2 / S5 / S6 / S7 / S10，以及 S8 的 MATCH 路径），另有 2 个（S3 / S4）出自工作区里尚未提交的回收站代码，在进入主干前被拦下：
   - **`backup.sh` 在文档所述的 Docker 部署下根本跑不起来**（自 v1.2.0 起）—— 也就是说，标准部署形态下此前从未有过可用的备份；这是本轮最重的一条（S10）；
   - 反向代理后面「每 IP 10 个 WS 连接」塌缩成**全站 10 个**（影响项目自带的 Caddy 生产部署）；
   - 旧版 `store.json` 迁移后文件引用边不重建 → 启动清理会删掉**被正文引用的**附件；
   - 回收站里的 Pad 占用 `MAX_PADS` 配额 → 删满 50 个后 30 天内无法新建；
   - 搜索先按相关度截断 20 条再做权限过滤 → 多用户实例上自己的 Pad 可能搜不到；
   - 备份只被「生成」而从未被「校验」→ 坏快照要到恢复那天才发现；
   - 启动不检查数据库完整性 → 带着损坏的库继续对外读写；
   - 退出登录时吊销令牌落库失败被静默吞掉 → 重启后该令牌重新生效；
   - 两处绕过 `safeClose()` 的直接 `ws.close()`。
   另有依赖安全公告 17 项（含 1 个 critical），`npm audit` 现为 **0**。
4. **「换语言重构」的结论是不做**（§5）：数字显示热路径不受运行时限制，而重写要丢掉 138 例集成测试 + 17 例 E2E 沉淀的行为规格，且文件转换链（mammoth / pdf-parse / read-excel-file / turndown）在 Rust/Go 生态里没有同等保真度的替代。
5. **同样重要的是「量过之后没改」的部分**：SQLite 的 `cache_size` / `mmap_size` / `temp_store` 实测无收益（还多占 2–3 MB RSS），已回退；快照合并事务没有可测的延迟变化，保留它的理由是一致性而非性能。数字见 §8。

---

## 1. 调研：赛道数据快照

### 1.1 头部项目（GitHub REST API，2026-12-04）

| 项目 | ★ 2026-12 | ★ 2026-09 | 增量 | open issues | 主语言 | 许可 | 最近推送 |
|---|---:|---:|---:|---:|---|---|---|
| AFFiNE | 82,343 | 72,107 | +14% | 678 | TypeScript | 自定义 | 2026-12-04 |
| Memos | 64,877 | 62,724 | +3% | 90 | Go + React | MIT | 2026-12-02 |
| Joplin | 57,467 | — | — | 665 | TypeScript | 自定义 | 2026-12-04 |
| SiYuan | 47,527 | 46,116 | +3% | **5** | TypeScript + Go | AGPL-3.0 | 2026-12-04 |
| Outline | 41,476 | 40,421 | +3% | 59 | TypeScript | 自定义 | 2026-12-04 |
| TriliumNext | 39,274 | 37,665 | +4% | 589 | TypeScript | AGPL-3.0 | 2026-12-04 |
| Docmost | 22,511 | 21,547 | +4% | 228 | TypeScript | AGPL-3.0 | 2026-12-04 |
| Etherpad | 18,645 | 18,517 | +1% | **16** | TypeScript | Apache-2.0 | 2026-12-03 |
| CodiMD | 10,166 | 10,138 | 0% | 360 | JavaScript | AGPL-3.0 | 2025-10-02 |
| CryptPad | 8,122 | 7,876 | +3% | 376 | JavaScript | AGPL-3.0 | 2026-12-04 |
| HedgeDoc | 7,537 | 7,390 | +2% | 283 | TypeScript | AGPL-3.0 | 2026-12-04 |
| SilverBullet | 6,722 | 5,981 | **+12%** | 266 | TypeScript | MIT | 2026-12-04 |
| Rustpad | 4,088 | 4,075 | 0% | 24 | Rust | MIT | 2025-02-02 |
| flatnotes | 3,290 | 3,208 | +3% | 124 | Vue | MIT | 2026-08-29 |

> 2026-09 列取自 [competitive-analysis.md 附录 B](competitive-analysis.md)。Memos 的「主语言」由 API 按代码量判定为 TypeScript（React 客户端），后端仍是 Go。

### 1.2 三个值得注意的信号

**信号 1：增长在放缓，治理在分化。** 头部项目三个月星数增量多在 1%–4%，只有 AFFiNE（+14%）和 SilverBullet（+12%）明显跑赢。开源 issue 治理的差距比星数差距更说明问题：SiYuan 47.5k★ 只有 5 个 open issue，Etherpad 18.6k★ 只有 16 个；CodiMD 积压 360 个且一年多没有推送 —— 维护者的响应节奏比功能清单更能决定项目寿命（与第一轮分析一致，这里用新数据再次确认）。

**信号 2：新入局者清一色选 Rust，但都很小。** 关键词搜索（`collaborative markdown editor self-hosted` 等 5 组，按星数排序）返回的 2026 年新项目里，排名靠前的无一超过 52★：`refmdio/refmd`（Rust，18★）、`ortic/WikiCraft`（Rust，9★）、`muesli-dot-md/muesli`（Rust，3★，CRDT + AI Agent 原生）、`mr-karan/paraph`（Rust）。再叠加两个已知的迁移案例 —— Rustpad（Rust，4.1k★）与 SilverBullet（服务端迁 Rust，见第一轮分析）——「小内核用 Rust 重写」确实是这个细分方向的趋势。这是 §5 评估「要不要换语言」的直接输入。

**信号 3：CRDT + Yjs 已是协作内核的默认答案。** 新项目几乎全部基于 Yjs/Hocuspocus；老项目里 HedgeDoc 2.x 已完成 OT → Yjs 的重写。但这个结论对 CoMark **不构成行动项**：第一轮代码级对标已经论证过（[competitive-analysis.md §8.2](competitive-analysis.md#82-明确不采纳项)），局域网 / 小团队场景下 CRDT 的优势用不上，代价是全栈更换。

---

## 2. 一手源码证据 → 对本项目的启示

> 以下均来自对标仓库的稀疏浅克隆（2026-12-05 拉取），只读核对，未执行任何对标代码。

| 项目 | 证据（文件） | 做法 | 对 CoMark 的启示 |
|---|---|---|---|
| **SiYuan** | `kernel/sql/database.go:353-359`、`kernel/util/sqlite_cache.go` | 连接 DSN 一次配齐：`journal_mode=WAL` + `busy_timeout=7000` + `_cache_size=-128000`（桌面 128MB）/ `-16384`（移动端 16MB），按运行环境分级；**历史库（`HistoryDBPath`）与主库是不同的 SQLite 文件** | ① SQLite 调优要「一次配齐 + 按环境分级」，CoMark 目前只配了 WAL / busy_timeout / synchronous 三项（`src/db/sqlite.ts:150-157`）—— 补齐的三项经 bench 实测**无收益，已回退**（§8 P5）；② 历史库分离能让主库保持小巧（备份快、checkpoint 便宜）—— 本轮先记录为后续方向（§6） |
| **Etherpad** | `settings.json.template:629`（`trustProxy`） | 反向代理信任是**一等配置项**，一个开关决定应用是否采信 `X-Forwarded-*` | CoMark 的 `TRUST_PROXY_HOPS` 只作用于 Express 的 `req.ip`（HTTP 限流），**WS 握手不经过 Express，从不读取代理头** → 本轮 S1 |
| **HedgeDoc** | `backend/src/config/security.config.ts:20-69` | 限流按「公开 API / 已认证 / 未认证 / 认证接口」分桶，上限与窗口均可配 | CoMark 已有按路由的独立限流器（注册 / 解锁 / 上传 / 删除），方向一致；本轮不新增 |
| **SilverBullet** | `bench/lua.bench.ts` 等 3 个文件 | 性能基准是一等公民脚本 | CoMark 此前所有性能结论都来自代码推理 → 本轮新增 `bench/run.js`（§3） |
| **Rustpad** | `rustpad-server/src/*.rs` 共 **705 行** | Rust 实现的极简 OT 服务端 | 重写成本的标尺：705 行对应的是「无鉴权、无文件、无历史、无搜索」的功能面（§5） |

---

## 3. 量化基线（优化前）

**工具**：`npm run bench`（新增 `bench/run.js`，零新依赖）。起一个真实服务进程（与 `tests/helpers.js` 同一 spawn 形态），语料在服务停止时直接种入 SQLite，输入全部由固定种子生成，可复现。
**环境**：Apple Silicon 开发机 · Node v26.7.0 · better-sqlite3 · 绝对数值依赖机器，**只用于同机前后对比**。

| 场景 | 说明 | p50 | p95 | p99 | max |
|---|---|---:|---:|---:|---:|
| boot | spawn → 监听（50 个 Pad × 10KB + 1 万文件行） | 263 ms | | | |
| patch 1KB | 200 次击键的 WS 往返 | 0.10 | 0.31 | 2.04 | 7.49 |
| patch 10KB | 同上 | 0.12 | 0.19 | 0.75 | 1.70 |
| patch 90KB | 同上（接近 10 万字符上限） | 0.19 | 0.66 | 4.14 | 4.20 |
| revision | 90KB，**每次写入都落快照**（上限压力） | 0.37 | 4.86 | 7.13 | |
| fanout | 1 发送端 + 24 接收端，150 个补丁 | 0.34 | 0.96 | 2.93 | 5.27 |
| **state** | **`GET /api/state`，1 万条文件行** | **7.81** | **10.90** | **13.55** | **14.70** |
| search MATCH | `"needle7x"`（FTS5） | 0.43 | 1.04 | 3.27 | |
| search LIKE | `"架构"`（2 字符走 LIKE 路径） | 0.63 | 1.93 | 7.42 | |

单位 ms。实测时 `/api/state` 返回 15 个 Pad / 2000 个文件 —— 也就是说为了输出 2000 行，它物化并丢弃了另外 8000 行。

**怎么读这张表**

- **击键路径不是瓶颈。** 90KB 正文下每次击键把整篇正文写回 SQLite，往返中位数也只有 0.19 ms：`better-sqlite3` 是同步 C 绑定，WAL + `synchronous=NORMAL` 下提交不 fsync。AGENTS.md 里「不要把正文写入做成防抖」的取舍有数据支撑了 —— 写放大的代价（600 次击键后 WAL 约 5MB）远低于直觉。p99 的 2–4 ms 尖峰来自 WAL checkpoint 与 FTS 节流刷盘，属于预期行为。
- **`/api/state` 是唯一的热点**，比击键慢 40–60 倍，且调用频率不低：每个在线客户端在每次 `pad-created` / `pad-updated` / `pad-deleted` / `pad-restored` 广播后都会重拉一次。
- **快照的成本可接受但有浪费**：每次落快照 p95 4.86 ms，是因为 INSERT、裁剪、回写节流元数据是**三次独立提交**。默认节流下（每 50 个版本或 5 分钟一次）无感；合成一个事务消掉了「快照已写、账本未更新」的崩溃中间态 —— 至于延迟，实测并没有可测的变化（§4.2 P3、§8）。

---

## 4. 本轮方案

### 4.1 数据安全

#### S1 · 反向代理后面 WS 每 IP 上限塌缩成全站上限

- **现象**：项目自带的生产部署（`docker-compose.yml`：Caddy → app，`TRUST_PROXY_HOPS=1`）下，**全站最多只能有 10 个并发 WebSocket**，第 11 个客户端被 `1013 Connection limit reached for this IP` 拒绝。
- **证据**：`src/ws/index.ts:74` 用裸 `req.socket.remoteAddress` 作为每 IP 计数键。WS 握手走原生 HTTP 的 `upgrade` 事件，不经过 Express 中间件，`app.set('trust proxy', TRUST_PROXY_HOPS)` 对它不生效。代理后面所有连接的 socket 地址都是代理本身。`docker-compose.yml` 里该变量的注释（"collapsing ... the per-IP WebSocket cap into one shared bucket"）声称已经修好，实际只修了 HTTP 一半。
- **附带问题（IPv6）**：HTTP 限流器的默认 keyGenerator 已把 IPv6 归一到 /56（`express-rate-limit` v8，已核实 `node_modules/express-rate-limit/dist/index.cjs:48-57, 839-847`），WS 这条路没有做 —— 一个 /64 里的客户端换地址即可绕过连接上限。
- **做法**：新增 `src/utils/clientIp.ts`：
  - `resolveClientIp(req)`：`TRUST_PROXY_HOPS = N > 0` 时取 `X-Forwarded-For` 从右数第 N 个地址（与 Express「信任 N 跳」语义一致，N=1 即代理追加的那一项）；N=0 时忽略该头。**头里的地址数少于信任跳数时视为不可信，回退到 socket 地址**（这里比 Express 更保守：宁肯让客户端共享代理的桶，也不采信可能由客户端伪造的最左项）。
  - `clientIpKey(ip)`：复用 `express-rate-limit` 的 `ipKeyGenerator` 做 IPv6 /56 归一，使 WS 与 HTTP 两套限流的键口径一致。
  - `src/ws/index.ts` 的预留 / 计数 / `ws.ipAddress` 全部改用它。
- **验收**（`tests/security.test.js`，4 例，修复前全部失败）：`TRUST_PROXY_HOPS=1` + 每 IP 上限 3 时，两个各自携带不同 `X-Forwarded-For` 的客户端各得 3 个连接、第 4 个各自被拒（修复前第二个客户端一个都连不上）；`TRUST_PROXY_HOPS=0` 时客户端自填的头不能分裂桶；`=2` 时按从右数第 2 个地址计数，头里地址数不足时回退到 socket 地址共用一个桶；同一 /56 内轮换 IPv6 地址的客户端仍落在同一个桶。
- **部署注意**（已写进 `.env.example`）：该变量现在对 WS 同样生效，所以「只有在真的处于反代之后才设置」这条变得更要紧 —— 直连公网却设了 `TRUST_PROXY_HOPS≥1`，客户端就能用伪造的头分裂自己的 WS 桶（HTTP 限流此前已有同样的暴露面，现在两者口径一致）。

#### S2 · 旧版 `store.json` 迁移后不重建文件引用边 → 被引用的附件被删

- **现象**：从 JSON 存储升级上来的实例，**启动时的首次 TTL 清理会删掉正文中引用的旧附件**（删 DB 行 + 磁盘 unlink，不可恢复）。
- **证据**：`src/db/sqlite.ts:174-181` 的顺序是 `reconcileSearchIndex()` → `padFileRefs.rebuildAll()` → `migrateFromJSON()`。引用边在迁移**之前**重建，此时 `pads` 表还是空的；迁移完成后没有任何地方再刷一次。随后 `server.ts` 在 listen 之后立刻跑 `cleanupExpiredFiles()`，迁移来的文件 `created_at` 早已超过 72 小时，且 `pad_file_refs` 里没有边（`src/db/files.ts:79-90`）→ 全部命中过期条件。FTS 没有踩到同一个坑纯属巧合 —— `pad_ai` 触发器在 INSERT 时顺手补了索引，引用边没有对应的触发器。
- **做法**：`migrateFromJSON()` 移到 `reconcileSearchIndex()` 与 `rebuildAll()` 之前，让两个派生索引都在**完整数据**上构建。
- **验收**：用超过 TTL 的旧 `store.json`（Pad 正文引用一个文件）启动，等首轮清理跑完后文件行与磁盘文件都还在。→ `tests/smoke.test.js`「legacy store.json migration keeps attachments referenced by a pad body」，修复前失败（文件行与磁盘文件在首轮清理中被删除）。

#### S3 · 回收站里的 Pad 占用 `MAX_PADS` 配额

- **现象**：删满 50 个 Pad 之后，界面上一个 Pad 都看不到，却无法再新建 —— 提示「Maximum 50 pads reached」，直到 30 天后回收站过期或手动彻底删除。
- **证据**：`src/db/pads.ts:63-65` 的 `count()` 是 `SELECT COUNT(*) FROM pads`，没有 `deleted_at IS NULL`；`padService.createPad`（`src/services/padService.ts:334`）用它对比 `MAX_PADS`。设计文档 [revision-history-and-trash.md](revision-history-and-trash.md) 没有对这一点做过决定（它只约束了快照总量的上界）。
- **做法**：`count()` 只统计未删除的 Pad。回收站本身受 `TRASH_TTL_DAYS` 时间约束，不占配额在语义上才自洽。
- **验收**：库里已有 50 个软删 Pad 时，新建 Pad 仍然返回 200。→ `tests/trash.test.js`「trash: soft-deleted pads do not count toward the MAX_PADS ceiling」，同时断言上限对**活跃** Pad 依然生效（50 个活跃 Pad 时第 51 个仍被拒）。

#### S4 · 两处直接调用 `ws.close()`

- **证据**：`src/services/padService.ts:394`（设密码后踢出其他端）、`src/services/inviteService.ts:101`（吊销邀请后断开）都是 `ws.close(code, reason)` 外面套一个空 `catch {}`。AGENTS.md 明文要求「任何关闭都必须走 `safeClose()`」。两处的原因字符串目前都是短常量，不会触发 123 字节的 RangeError，所以**现在没有实际故障** —— 但这是规范被无声违反，且空 `catch` 正是 AGENTS.md 自己禁止的写法。
- **做法**：改用 `safeClose`，并加一道机器约束：`eslint.config.mjs` 用 `no-restricted-syntax` 禁止 `ws.close(...)`（`src/ws/close.ts` 是唯一豁免），在 pre-commit（lint-staged）与 CI 两处生效。这条规则早已写在 AGENTS.md 里却仍被违反了两次，说明只靠文档约束不住。

#### S5 · 备份「存在」但从未被校验

- **证据**：`scripts/sqlite-backup.js` 调用 SQLite backup API 生成快照后只打印一行 `sqlite snapshot ok`，没有对**快照本身**做任何检查；`backup.sh` 也不核对附件目录与 `files` 表是否对得上。一个页损坏的快照、或者丢了半个附件目录的 tgz，要到恢复那天才会被发现。
- **做法**：`sqlite-backup.js` 在快照完成后打开**快照文件**跑 `PRAGMA integrity_check`（完整版而非 `quick_check`：这里不在请求路径上，慢一点无所谓），并逐行核对 `files` 表的磁盘文件存在性：
  - 完整性检查不是 `ok` → 退出码 1；
  - 有 `files` 行对应的磁盘文件缺失 → 退出码 2，并打印缺失数量（前若干条样例）。
  - 两者都会让 cron 任务显式失败，而不是安静地产出一个不可用的备份。
  - 同时打印行数摘要（Pad / 回收站 / 文件 / 修订），进备份日志。
- **实施中细化（与快照并存的那一次删除）**：校验的是快照、比对的是仍在被写入的线上目录，所以「文件不在磁盘上」有两种成因 —— 真丢了，或者在快照之后被用户正常删除。后者不该让当天的备份报错，否则一次偶然的并发删除就会训练运维忽略这个退出码。区分办法是回查**线上库**：该文件行已不存在 → 记为 `raced`，只提示一行、不失败；线上库仍引用它 → 记为 `lost`，退出码 2。拿不到线上句柄时按 `lost` 处理（宁可误报）。`verify()` 从 CLI 里导出，使这三种情形都能被直接测试。
- **验收**（`tests/integrity.test.js`，4 例）：正常快照 → 退出码 0、`integrity_check` = ok、行数一致；人为删掉一个仍被引用的附件 → 退出码 2；把库文件写坏 → 不可能产出「校验通过」的快照，退出码 1；快照之后被删除的文件不算丢失（线上无该行 → 0；线上仍有该行 → 2；无线上句柄 → 2）。退出码表与处置见 `docs/DEPLOYMENT.md` §5 / §9。

#### S6 · 启动时不检查数据库完整性

- **证据**：`src/db/sqlite.ts:open()` 打开后直接进入 schema 迁移与索引重建。如果库文件已经损坏（掉电、介质故障、恢复了坏备份），实例会带着损坏的库继续对外服务，读路径随机 500、写路径可能把损坏面扩大，而 `/api/health` 依然是 200。
- **做法**：`open()` 在设置 WAL **之前**先跑一次 `PRAGMA quick_check`（顺序有讲究：设 WAL 要改写文件头，损坏的库可能在拿到结论之前就抛错），结果缓存在模块内。检查不过 → 进入**只读降级**：跳过 schema 迁移与两个派生索引的重建（往坏库里写只会扩大损坏面），`/api/health/ready` 返回 503，`/api` 下的非 GET 请求返回 503 `{ code: 'DB_INTEGRITY' }`，WS `patch` 以关闭码 **1013** 拒绝且不应用；读请求照常处理（坏页所在的表除外）。不做静默修复、也不拒绝启动 —— 与配置自检的口径一致：启动循环比降级运行更糟。
- **为什么从「只暴露」加强到「只读」**：方案初稿只打算把问题暴露给 readiness 探针与日志。但 readiness 503 只影响 `deploy.sh` 的发版判断，Docker 的健康检查用的是不查库的 `/api/health`，容器不会被摘掉流量 —— 也就是说带着坏库它照样接写请求。既然结论已经是「库坏了」，继续往里写没有任何好处。
- **代价**：启动时间随库体积线性增长，实测约 **0.2 ms/MB**（0.2 MB → 0.2 ms，27 MB → 5–13 ms，141 MB → 26 ms，280 MB → 54 ms）。对默认配置（50 Pad × 10 万字符上限 ≈ 5 MB 正文）是个位数毫秒。
- **验收**（`tests/integrity.test.js`）：把库文件人为写坏后重启 → readiness 503、liveness 200、读请求正常、HTTP 写 503 `DB_INTEGRITY`、WS 补丁被 1013 关闭且正文未变。

#### S7 · 吊销令牌落库失败被静默吞掉

- **证据**：`src/db/revokedTokens.ts:17-26` 的 `set()` 先写内存 Map 再写 SQLite，持久化部分包在 `catch {}` 里。退出登录时如果这次写入失败（`SQLITE_BUSY`、磁盘满），当前进程内令牌仍然被拦，但**重启后它会重新生效** —— 「退出登录」在重启后失效。属于低概率但方向错误的安全相关失败路径。
- **做法**：数据库已打开而写入失败时记 `logger.warn`（带错误），日志里明说后果：`Failed to persist a revoked session token; it will be valid again after a restart`。数据库未初始化时保持静默（关停窗口内的正常情况）。这一项**没有配套的回归测试** —— 改动只是一行日志，为此在子进程里制造一次 SQLite 写失败不值当；如实记录，不假装覆盖。

#### S8 · 搜索先截断再做权限过滤

- **现象**：多用户实例上，如果其他人的 20 个 Pad 比你的 Pad 排名靠前，搜索结果里就**看不到自己的 Pad**。
- **证据**：`src/db/pads.ts:301-319` 的 `searchPads` 在 SQL 里 `ORDER BY bm25(...) LIMIT 20`；`src/app.ts:176-191` 随后才逐条做 `canAccessPad` 过滤。LIKE 路径（`searchPadsLike`）同样带 `LIMIT 20`。
- **做法**（比方案里的「去掉 LIMIT、路由层边过滤边计数」更收口）：`padService.search` 先解析出「可访问**且**已解锁」的 Pad id 集合（元数据查询，≤ `MAX_PADS` 行），把它作为 `id IN (...)` 下推进 SQL，**权限过滤先于 `LIMIT 20`**；短词的 LIKE 条件同样折进 SQL（混合查询在 SQL 里 AND），不再把无权访问的行取出来再丢掉 —— 它们的正文根本不出 SQLite。`/api/search` 路由因此瘦成一行，拼接逻辑全部收进 service。
- **验收**（`tests/smoke.test.js`，2 例，修复前失败）：21 个他人的私有 Pad 与 1 个自己的 Pad 同时命中「zanzibar」与「架构」时，结果里有自己的 Pad（他人视角被 20 条上限截断，行为不变）；混合查询「arch 架构」只返回两个词都命中的 Pad（只命中其中一个的不返回）。

#### S9 · 依赖安全公告（实施中追加）

- **现象**：旧 lockfile 上 `npm audit` 报 **17 项（2 critical / 5 high / 10 moderate）**。与本项目运行时直接相关的几条，每一条都正对着本项目赖以防护的机制：
  - **critical** `proxy-addr` < 2.0.8 —— 经 IPv4-mapped IPv6 信任子网的 IP 伪造（GHSA-jqcg-44mw-7w3h）。它正是 `TRUST_PROXY_HOPS`「信任 N 跳」的解析器：S1 把 WS 的每 IP 上限也接到了同一套语义上，如果这一层本身可被伪造，限流就形同虚设。
  - **high** `ws` < 8.23.0 —— 对 ping 自动回 pong 不设上限导致的内存耗尽（GHSA-37g9-w4hg-h9qr）；本项目靠 30s ping/pong 心跳清理幽灵连接，正走在这条路径上。
  - **high** `adm-zip` ≤ 0.6.0 —— 声明解压尺寸不可信导致的内存失控、CVE-2026-39244 修复（解压炸弹防护）可通过声明尺寸为 0 绕过、异步 DEFLATE 的未处理错误会让进程崩溃等 7 条。AGENTS.md 记录的两层归档护栏（`assertSafeArchive`）本来就是为这类问题自建的，上游修复到位后属于纵深防御补齐。
  - **high** `body-parser` < 2.4.0（压缩请求体尾部多余字节的 DoS）、**high** `zod` < 4.6.6（超大受约束集合的校验内存耗尽 —— 全部入参校验都走它）。
  - 其余（`cross-spawn` 的 Windows 命令注入、ESLint / minimatch / brace-expansion 等）在开发依赖链上，不进生产镜像。
  CI 的 `npm audit --audit-level=high` 步骤在这些公告发布后会转红。
- **做法**：`npm audit fix`（不带 `--force`，不做跨大版本升级），只动 lockfile（37 个版本位）。`better-sqlite3` / `prebuild-install` / `esbuild` 不在变更之列，原生构建产物原样保留（当时专门核对过）。
- **验收**：`npm audit` = 0；lockfile 与 `package.json` 同步（`dependencies` / `devDependencies` 逐项相等，CI 的 `npm ci` 不会因不同步失败）；全量集成测试 + E2E 在新依赖上通过。

#### S10 · `backup.sh` 在容器里根本跑不起来（实施末期发现）

- **现象**：文档里的标准部署（Compose + Caddy）下，`./scripts/backup.sh` 第一步就以 `Cannot find module 'better-sqlite3'` 失败。`deploy.sh` 把备份失败降级成一行 `warning: backup failed, continuing`，cron 里则是每晚一条报错 —— 自 v1.2.0 引入以来一直如此。也就是说，标准部署形态下此前**从未有过可用的备份**；S5 加的校验如果落在一个跑不起来的脚本上，毫无意义。
- **怎么发现的**：回填本文档时核对一句注释（「退出码由 `backup.sh` 透传」），顺着读到脚本是被 `docker cp` 进容器 `/tmp/`、再以 `node /tmp/sqlite-backup.js` 执行的。
- **证据**：Node 的 `require` 从**脚本所在目录**向上找 `node_modules`，与工作目录无关；镜像里依赖装在 `/app/node_modules`，而 Dockerfile 与 compose 都没有设 `NODE_PATH`。把同一份脚本放到模块树之外启动，本地复现出同样的错误。v1.2.5 的「备份恢复演练」是在宿主机直跑脚本的，绕过了这一步，所以没暴露；S5 最初的三例测试同样是从项目目录内启动脚本 —— 它们验证的是脚本**做什么**，而不是 `backup.sh` **怎么调用它**。
- **做法**：校验脚本改为暂存在数据卷里（`/app/data/backups/`），以 appuser 身份经 stdin 写入，再从那里启动：
  - 位置在 `/app` 之下 → `require` 向上走到 `/app/node_modules`，不依赖已废弃的 `NODE_PATH`；
  - 文件归 appuser → 清理时删得掉（`docker cp` 进 `/tmp` 的文件归 root，appuser 在粘滞目录里删不掉）；
  - 根文件系统只读、`/tmp` 是 `noexec` 的 tmpfs，数据卷是唯一可写且属于应用用户的持久位置 —— 快照本来就暂存在这里。
  - 同时加了 `EXIT` trap：无论成败都清掉本次暂存的快照 / 归档 / 脚本。校验现在**会**失败（退出码 1 / 2），而 `set -e` 下失败会跳过原来那句清理；一个每晚重复的失败会在数据卷里每晚留下一整份库快照，挤占的正是线上库写入的那块磁盘。
  - 否决的两个方案：经 stdin 喂给 `node -`（此时 `require.main === module` 为 false，脚本入口判断不触发，`main()` 不执行 —— 会把「备份失败」变成「备份静默空跑」，更糟）；`NODE_PATH`（能解析，但解决不了属主与清理）。
- **验收**（`tests/integrity.test.js`，1 例，对 HEAD 版 `backup.sh` 跑红）：脚本放在「替身 `/app`」之下时完整跑通（快照 + 完整性检查 + 附件核对），放在别处时报找不到模块；`backup.sh` 必须从数据卷下启动脚本、不得回到 `docker cp` 到 `/tmp`、必须设置 EXIT trap。
- **未能验证的部分（如实记录）**：本机没有任何容器运行时，修复后的脚本**没有在真实容器里跑过**。上面的测试覆盖的是它依赖的机制（按目录解析、位置契约），不是 Docker 本身。首次部署后请手动跑一次 `./scripts/backup.sh` 并确认退出码为 0 —— 这一步已写进 DEPLOYMENT §5。

### 4.2 性能

#### P1 · 性能基准成为一等公民

- 新增 `bench/run.js` + `npm run bench`（详见 §3）。它不是测试、不进 CI 门禁（绝对数值依赖机器），用途是**同机前后对比**。
- 写这个脚本的过程本身就抓到了三个如果不量化就会一直成立的错误假设 —— 脚本头部把这三条写成了不变量，避免后人重蹈：复用 Pad 会把下一个场景的首个补丁变成「重复操作」被直接 ack 而不应用；`operationId` 必须带进程级随机前缀；基准正文不能超过 Pad 的 10 万字符上限。

#### P2 · `/api/state` 只查询可能可见的文件

- **问题**：`padService.getState`（`src/services/padService.ts:127-160`）调用 `findAllFiles()` 物化**全部**文件行再逐个过滤。
- **做法**：先算出「可访问且已解锁」的 Pad 集合（元数据查询，≤ `MAX_PADS` 行），再用 `WHERE pad_id IN (...)` 走已有的 `idx_files_pad_id` 索引只取这些 Pad 的文件。旧式无 Pad 归属的文件（`pad_id IS NULL`）保留原有分支。输出顺序（`created_at DESC`）与可见性语义**逐条保持不变**。
- **同类收口**：`fileService.clearFiles` 与 `padService.purgePadPhysically` 同样是「全部文件行里按 `pad_id` 过滤」，一并改走定向查询。
- **验收**：`npm run bench` 的 state 行；全部既有文件可见性测试（`tests/identity.test.js`）保持通过。

#### P3 · 修订快照的三次写入合成一个事务

- **问题**：`versionService.forceSnapshot` 依次调用 `createRevision` → `pruneRevisions` → `updatePadRevisionMeta`，三次独立自动提交。
- **做法**：下沉到 `db/revisions.ts`，用 `db.transaction()` 包成一次提交。既省提交开销，也让「快照已写、节流账本未更新」这种崩溃中间态不可能出现。
- **review 阶段修掉的两处**：① 正文缓存里的节流账本原先在事务**内部**更新 —— COMMIT 失败时行已回滚而缓存领先了一步，下一次写入会看到一个「刚落过快照」的时间，从而跳过那次本该补上的快照；改为提交成功后再同步缓存。② `maybeSnapshot` 改为尽力而为：它跟在一次**已经提交**的正文写入之后，快照失败（磁盘满、busy 超时）不应让外层 `applyPatch` 抛错 —— 那会让客户端收不到一条其实已保存的编辑的 ack。失败只记 error 日志；又因为账本只由提交成功的快照推进，下一次写入会自然重试。
- **验收**：`tests/revision.test.js` 9 例全过。bench 的 revision 行 p95 4.86 → 4.04 ms，**在噪声范围内，没有可测的延迟变化** —— 保留它的理由是一致性，不是性能（§8）。

#### P4 / P5 · 广播编码与 SQLite pragma —— 先量后定

- 广播（P4）：`ws.send(string)` 会在每个连接上各做一次 UTF-8 编码；改为先 `Buffer.from(json)` 一次、再向各连接发 Buffer。**结果：保留。** 端到端的 fanout 行测不出差别（p50 0.34 → 0.34 ms），于是另做了一个隔离的微基准：单次「90KB 正文 × 24 个接收端」广播的编码开销 0.042–0.091 ms → 0.002–0.019 ms。绝对值很小，但它随房间人数线性增长，而实现只多一行。一个必须保留的细节：`ws.send(buffer, { binary: false })` —— 不显式声明的话 Buffer 会以二进制帧发出，浏览器端收到的是 `Blob` 而不是字符串。
- SQLite pragma（P5）：对照 SiYuan 的做法评估了 `cache_size` / `mmap_size` / `temp_store`。**结果：否决，已回退。** bench 各行没有可测改善，常驻内存反而多 2–3 MB。按 §7 的约定（无可测改善的改动不保留）撤掉，并在 `open()` 里留了一行注释说明这是量过的结论，免得后人看到 SiYuan 的配置又搬一次。

---

## 5. 「必要时换语言重构」评估

**结论：本轮不重写，继续用 TypeScript。** 依据如下。

### 5.1 数字不支持「语言是瓶颈」

§3 的实测：单次击键往返 p50 0.10–0.19 ms，其中客户端 diff 占 0.02– 0.07 ms，服务端「解析 + DMP 应用 + SQLite 提交 + ack」 remainder 在 0.1 ms 量级。这条路径上真正吃时间的部分 —— SQLite 写入（`better-sqlite3` 是同步 C++ 绑定）、JSON 编解码、HTTP 解析 —— 都已经是原生代码。换成 Rust/Go 能优化的只是外面那层薄薄的 JS 胶水。

空载 RSS 约 125 MB（Node 基线），这是 Node 相对 Rust 真正的劣势所在；但项目已经用 `--max-old-space-size=384` + 容器 `mem_limit` 把它管住了。

### 5.2 重写的代价被低估了

| 要重写的东西 | 规模 | 说明 |
|---|---|---|
| 后端 | `src/` 约 6k 行 TS | 含 WS 协议、权限、FTS、文件生命周期、回收站 |
| **行为规格** | **138 例集成测试 + 17 例 E2E** | 这些测试本身就是最精确的需求文档，重写意味着**全部重写一遍** |
| 文件转换链 | `convert-worker.js` 约 900 行 | 依赖 mammoth / pdf-parse / read-excel-file / turndown —— Rust/Go 生态没有同等保真度的替代品；AGENTS.md 要求「转换语义对标 microsoft/markitdown」，这条纪律在重写后要从零重建 |
| 部署形态 | 单镜像 + `npm ci` | 换语言 = 换构建链、换基础镜像、重做 CI |

### 5.3 标尺：Rustpad 的 705 行

Rustpad 是这个赛道「Rust 重写」的最著名样本，服务端只有 705 行 —— 但它的功能面是：无鉴权、无文件、无历史、无搜索、无权限。CoMark 的差异化管理（写权限门控、Pad 口令、邀请、存储配额、回收站）在 Rustpad 里一项都没有。用 705 行去推「重写工作量」会差一个数量级。而且它自 2025-02 起没有新提交。

### 5.4 什么情况下应当重新评估

把「感觉慢」换成可判定的触发条件，任一成立就重开评估：

1. **目标硬件上实测不达标**：`npm run bench` 在目标硬件（如树莓派 / 低配 VPS）上击键 p95 > 50 ms，且剖析显示时间花在 JS 运行时而非 SQLite / IO。
2. **需要横向扩展**：单进程 + SQLite 单写者在多实例部署下不成立 —— 但那时的正确解法更可能是把协作内核抽成独立服务（Docmost 的做法），而不是整体换语言。
3. **转换链出现同等保真度的 Rust/Go 实现**，使最大的一块 JS 依赖可以替换。
4. **内存预算被压到 100 MB 以下**且无法通过调 `--max-old-space-size` 满足。

在那之前，每一轮性能工作都应该像本轮一样：**先用 `bench/run.js` 量，再决定改不改**。

---

## 6. 明确不做的事（本轮）

| 事项 | 理由 |
|---|---|
| 引入 CRDT / Yjs | 第一轮已论证；本轮未出现新信息推翻它。补丁协议 + 强制 `baseVersion` 在目标场景下够用，且 bench 证明击键延迟不是问题 |
| 历史库与主库分离（SiYuan 模式） | 有价值，但涉及数据迁移与双库备份/恢复流程，属于独立的迭代 |
| 操作审计日志（Docmost 模式） | 多用户部署下「谁删了 / 回滚了 / 改了口令」可追溯是有意义的能力，但它是新增功能而非缺陷修复，且会触碰全部破坏性写路径 —— 单独排一轮 |
| 图片粘贴改走文件上传（第一轮 P0-3） | 现有实现刻意把 data URL 限制在 ~56KB；bench 显示补丁成本在 90KB 正文下依然很低，它不是实测到的瓶颈。属于体验改进 |
| 应用层压缩 | `Caddyfile` 已有 `encode zstd gzip` |
| 会话 Cookie 改 `__Host-` 前缀 | 改名会让现有会话全部失效 —— 本项目里「注册即身份」，丢 Cookie 等于丢掉 Pad 所有权。收益不值得这个代价 |

---

## 7. 验收与回归

- 每个数据安全项至少 1 例回归测试；修复前该测试必须失败（先证明 bug 存在）。实际覆盖见 §8.1 —— S4 与 S7 两项没有配套测试，如实记录，不凑数。
- 全量 `npm run typecheck` / `npm run lint` / `npm run format:check` / `npm test` 全绿；E2E 全绿。
- 性能项以 `npm run bench` 同机前后对比为准；无可测改善的改动（P4 / P5）不保留。
- 涉及部署行为的变更（S1、S5、S6）同步进 `docs/DEPLOYMENT.md` 与 `.env.example` 注释。

---

## 8. 实施结果

### 8.1 门禁与测试

| 门禁 | 结果 |
|---|---|
| `npm run typecheck` | 0 errors |
| `npm run lint` | 通过，0 warning（含新增的 `no-restricted-syntax` 规则） |
| `npm run format:check` | 通过 |
| `npm test` | **152 / 152**（基线 138 + 本轮 14） |
| `npx playwright test` | **17 / 17** |
| `npm audit --audit-level=high` | **0**（基线 17） |

本轮新增的 14 例集成测试，按文件的实际用例数：

| 文件 | 用例数 | 本轮新增 | 对应项 |
|---|---:|---:|---|
| `tests/smoke.test.js` | 42 | +3 | S2（1）· S8（2） |
| `tests/security.test.js` | 13 | +4 | S1 |
| `tests/integrity.test.js`（新文件） | 6 | +6 | S5（4）· S6（1）· S10（1） |
| `tests/trash.test.js` | 11 | +1 | S3 |
| `tests/identity.test.js` · `convert` · `revision` · `write-access` · `concurrency` | 36 · 20 · 9 · 10 · 5 | 0 | — |

S1 / S2 / S3 / S5 / S6 / S8 / S10 的测试都是先跑红、再修复、再跑绿。提交前又做了两次「换回旧实现」的复核：把 `scripts/sqlite-backup.js` 临时换回 HEAD 版本复跑 S5 的前三例，确认它们在旧脚本上依然失败 —— 其中「坏库」一例最能说明问题，旧脚本对一个损坏的库照样打印 `sqlite snapshot ok` 并以 0 退出；把 `scripts/backup.sh` 换回 HEAD 版本，S10 的测试同样失败。「快照之后被删除的文件不算丢失」一例是 review 阶段针对第一版实现的两处错误补的（见 §8.3）。S4 由 ESLint 规则强制、S7 只改一行日志，两者没有配套测试。

> 分文件计数此前在 AGENTS.md / README 里已经过期（写的是 34 / 8 / 9 / 4，实际是 42 / 13 / 10 / 5），本次按测试运行器的输出重新数过。

### 8.2 性能：同机前后对比

单位 ms，`npm run bench`，同一台机器。基线行取自 §3；「后」为最终代码 + 升级后的依赖。

| 场景 | p50 | p95 | p99 | max | 结论 |
|---|---:|---:|---:|---:|---|
| boot | 263 → 301 | — | — | — | 单次采样，几十毫秒的起伏是噪声；`quick_check` 的真实代价单独量过：≈ 0.2 ms/MB |
| patch 1KB | 0.10 → 0.10 | 0.31 → 0.34 | 2.04 → 2.34 | 7.49 → 7.77 | 无变化 |
| patch 10KB | 0.12 → 0.12 | 0.19 → 0.21 | 0.75 → 0.54 | 1.70 → 0.57 | 无变化 |
| patch 90KB | 0.19 → 0.18 | 0.66 → 0.51 | 4.14 → 3.51 | 4.20 → 3.64 | 无变化 |
| revision | 0.37 → 0.37 | 4.86 → 4.04 | 7.13 → 7.34 | — → 7.34 | 噪声内；为一致性而保留 |
| fanout（24 接收端 · 150 补丁） | 0.34 → 0.34 | 0.96 → 0.64 | 2.93 → 2.86 | 5.27 → 4.03 | 无可测变化 |
| fanout large（24 接收端 · 90KB × 20） | — → 3.72 | — → 11.51 | — → 11.51 | — → 11.51 | 基线没采这一行（跑完基线后才加的场景），只有「后」值，不作结论 |
| **state**（`GET /api/state`，1 万文件行） | **7.81 → 3.10** | **10.90 → 4.32** | **13.55 → 5.38** | 14.70 → 5.42 | **−60% / −60% / −60%**，响应体不变 |
| search MATCH | 0.43 → 0.68 | 1.04 → 1.32 | 3.27 → 3.02 | — → 3.02 | p50 +0.25 ms |
| search LIKE | 0.63 → 1.00 | 1.93 → 1.69 | 7.42 → 1.77 | — → 1.77 | p50 +0.37 ms |

怎么读：

- **唯一的实质改善是 `/api/state`**，三个分位一致地降了 60%。它是每个在线客户端在每次 Pad 事件后都会重拉的接口，也是本轮开始时唯一实测确认的热点。
- **击键路径没有变快，也没有变慢** —— 这正是预期的：它本来就不慢。§0 的结论「不需要为了性能换语言」在改完之后依然成立。
- **搜索 p50 慢了 0.25–0.4 ms，这是修 S8 的代价**：权限过滤（可访问 Pad 的 `IN` 列表）与短词条件现在折在 SQL 里、先于 `LIMIT`，不再免费。p95 / p99 没有变差。用不到半毫秒换「自己的 Pad 一定搜得到」，值得。
- **P5 回退**：`cache_size` / `mmap_size` / `temp_store` 加上去之后各行的差异都在噪声内，常驻 RSS 多 2–3 MB。
- 基准机是 Node v26.7.0，而生产镜像与 CI 用的是 Node 20 / 22 —— **绝对数值只在同机、同版本的前后对比里有意义**，不要拿这张表去和别的机器比。

### 8.3 Review 发现（实施之后、提交之前）

对全部改动做了一遍逐行 review，并重跑了门禁。发现并修掉：

1. **备份校验的竞态分类写反了** —— 第一版把 `raced`（快照后被正常删除，不该报错）与 `lost`（线上仍引用、磁盘却没有）的判断条件弄颠倒，结果是真丢了文件不报、正常删除反而报。修正并补测试钉住三种情形。
2. **拿不到线上句柄时，所有缺失文件都被放过** —— 第一版把「无法确认」等同于「并发删除」。数据校验里的「无法确认」应当按最坏情况处理，改为 `lost`（退出码 2）。
3. **`open()` 的一次编辑残留了重复的完整性检查块与错位的注释** —— 清理；并把检查挪到设置 WAL 之前（设 WAL 要改写文件头，损坏的库可能在拿到结论前就抛错）。
4. **快照节流账本的缓存更新在事务内** —— 见 P3 的「review 阶段修掉的两处」。
5. **一条过时的 E2E 断言** —— `tests/e2e/password.spec.ts` 仍在断言英文文案 `do not match`，而工作区里的界面已改成中文「两次口令不一致」。不是本轮引入的（来自未提交的前端改动），但会让 CI 的 e2e 任务失败；断言已对齐，17 / 17。
6. **`backup.sh` 在容器里跑不起来（S10）** —— 不是看 diff 看出来的，而是回填本文档、核对「退出码由 `backup.sh` 透传」这句注释时顺藤摸出来的。教训很具体：S5 的测试从项目目录内启动脚本，于是「脚本做什么」被测到了，「运维脚本怎么调用它」没有。现在的测试按 `backup.sh` 的暂存位置调用它，并把那个位置钉成契约。

写基准脚本本身也踩了几个坑（复用 Pad 导致首个补丁被当成重复操作直接 ack、`operationId` 跨进程撞车、基准正文超过 10 万字符上限），都已作为不变量写进 `bench/run.js` 的头注释 —— 它们不是产品 bug，但每一个都会让数字悄悄失真。

### 8.4 部署者需要知道的行为变化

| 变化 | 之前 | 现在 |
|---|---|---|
| 反代后的每 IP WS 上限 | 所有连接都算代理自己，全站共用 10 个 | 按 `X-Forwarded-For` 从右数第 `TRUST_PROXY_HOPS` 个地址计数 |
| 启动时数据库损坏 | 带着坏库继续读写，`/api/health` 200 | 只读降级：`/api/health/ready` 503，写请求 503 `DB_INTEGRITY`，WS 补丁 1013 |
| `backup.sh` | 在标准 Docker 部署下第一步即失败（找不到 `better-sqlite3`）；即便跑通，也只要快照文件生成就算成功 | 能在容器内运行；快照过 `integrity_check` + 附件逐行核对才算成功；退出码 1 / 2 见 DEPLOYMENT §5 |
| 多用户实例上搜索 | 自己的 Pad 可能被他人的结果挤出前 20 | 先按可见范围过滤，再截断 |
| 回收站 | 占用 `MAX_PADS` 配额 | 不占 |

运维细节（退出码表、降级模式的处置、排障行）在 `docs/DEPLOYMENT.md` §3 / §5 / §9。

### 8.5 留给下一轮

- **S10 没有在真实容器里验证** —— 开发机上没有任何容器运行时。测试钉住的是它依赖的机制（按目录解析、暂存位置契约、无条件清理），不是 Docker 本身。升级到这一版后请**手动跑一次** `./scripts/backup.sh`，确认退出码为 0、`backups/` 下出现 `.db` 与 `-files.tgz`；这是本轮唯一一条需要人来完成的验收。
- **S7 没有回归测试**：要测它得在子进程里制造一次 SQLite 写失败，收益与成本不成比例，暂不做。
- **`fanout large` 缺基线**：下次跑 bench 时它会有自己的「前」值。
- **历史库与主库分离**（SiYuan 模式）与**操作审计日志**：有价值，但各自是独立的一轮（§6）。
- **在目标硬件上复测**：本轮数字来自开发机。§5.4 的四条「重新评估换语言」的触发条件，需要在真实的低配 VPS / 树莓派上跑一次 `npm run bench` 才有结论。
