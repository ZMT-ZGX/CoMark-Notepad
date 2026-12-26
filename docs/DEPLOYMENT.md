# 自托管部署与运维手册

面向「部署到自己的服务器」的完整流程：**Docker Compose + Caddy 自动 HTTPS**。
日常开发请继续用 `cargo run`；本文只覆盖生产部署。

---

## 1. 前置条件

| 项目 | 要求 |
|---|---|
| 服务器 | 任意能跑 Docker 的 Linux（含 1 vCPU / 2GB 内存的小机型） |
| Docker | Docker Engine + **Compose v2**（`docker compose version` 有输出） |
| 域名 | 一个已指向本服务器 A/AAAA 记录的域名 |
| 端口 | **80 与 443 必须对外开放**，Caddy 用 80 完成 ACME 校验才能签发证书 |

---

## 2. 首次部署

```bash
git clone <your-repo> comark-notepad
cd comark-notepad

cp .env.example .env
# 必填两项：
#   SESSION_SECRET  —— openssl rand -hex 32
#   PUBLIC_ORIGIN   —— https://notepad.example.com
# 注意：.env.example 默认 WRITE_ACCESS_MODE=gated；首次部署请顺手填写
#   WRITE_PASSPHRASES 或 ADMIN_TOKEN（纯受信局域网可改回 open）。
chmod 600 .env          # .env 含会话签名密钥，禁止其他用户读取

# 把 Caddyfile 里的 notepad.example.com 换成你的域名（Caddy 依据它申请证书）
$EDITOR Caddyfile

docker compose up -d --build
docker compose logs -f
```

`PUBLIC_ORIGIN` 必须以 `https://` 开头。生产环境的会话 Cookie 带 `Secure` 标志，
若这里写成 `http://`，浏览器会丢弃 Cookie，表现为**登录无反应**。该情况启动时会有告警。

### 从 v1.x（Node.js）平滑升级至 v2.0.0（Rust）

- **数据原位兼容**：v2.0.0 完整保留原有 SQLite Schema（含 FTS5 与 `store.json` 迁移）、`scrypt` 密码哈希、HMAC-SHA256 会话令牌与上传文件目录布局，现有 `/app/data/store.db` 与 `/app/data/files/` 无需手工迁移即可直接启动（升级前仍建议先执行一次 `./scripts/backup.sh`）。
- **配置与镜像变化**：
  - 无需再配置 `NODE_OPTIONS`，`docker-compose.yml` 默认 `mem_limit` 已调整为 `1024m`。
  - 健康检查与脚本统一使用 `curl`（替代旧版 `wget`）。
  - 备份与恢复校验改由内置子命令 `/app/comark-notepad backup` 与 `/app/comark-notepad verify-restore` 完成，不再依赖 Node.js 与 `better-sqlite3`。
  - 日志级别继续由 `LOG_LEVEL` 控制；如需更细粒度过滤，可设置 `RUST_LOG`。

---

## 3. 验证部署

```bash
# 容器健康状态（Docker 每 30s 探测一次）
docker inspect --format '{{.State.Health.Status}}' comark-notepad

# 就绪探针：确认数据库可访问、且通过了启动时的完整性检查
docker compose exec comark-notepad curl -sf http://127.0.0.1:8000/api/health/ready

# 从公网验证（应返回 200）
curl -i https://notepad.example.com/api/health
```

两个探针的区别：

- `/api/health` ——**存活探针**，只看进程是否活着，**不碰数据库**。Docker 连续失败会重启容器，
  因此它故意不查询 SQLite，避免进程因一次繁忙的 checkpoint 而被误杀。
- `/api/health/ready` ——**就绪探针**，会查数据库并返回 `pads` / `files` 数量；数据库不可用时返回 503。
  启动时的数据库完整性检查未通过时同样返回 503（`database integrity check failed`）。
  `scripts/deploy.sh` 用它判断新版本是否可用。

> 注意：`/api/health` 早期版本曾返回 `pads`/`files` 字段，现已移到 `/api/health/ready`。
> 若你有外部监控读取这两个字段，请改指到就绪端点。

---

## 4. 更新与回滚

```bash
./scripts/deploy.sh --pull      # 拉代码 → 备份 → 构建 → 重启 → 等健康检查
./scripts/deploy.sh             # 不拉代码，用当前工作树构建
```

脚本行为：

1. 部署前**自动备份**（若容器在跑）。
2. 给当前镜像打 `comark-notepad:rollback` 标签。
3. 构建并启动新容器。
4. 等容器变 `healthy`；**超时则自动回滚**到上一个镜像并重启。

需要人工回滚时：

```bash
docker tag comark-notepad:rollback comark-notepad:local
docker compose up -d --no-deps comark-notepad
```

---

## 5. 备份与恢复

### 备份

```bash
./scripts/backup.sh
# BACKUP_DIR=/mnt/nas/notepad RETENTION_DAYS=30 ./scripts/backup.sh
```

产出 `backups/<时间戳>.db`（数据库）与 `backups/<时间戳>-files.tgz`（上传文件）。
默认保留 14 天。

推荐加一条 cron（每天 03:00）：

```cron
0 3 * * * cd /srv/comark-notepad && ./scripts/backup.sh >> /var/log/notepad-backup.log 2>&1
```

脚本通过 SQLite 的 backup API 取快照，**而不是 `cp store.db`**——服务运行时数据库旁有
`store.db-wal`，直接拷贝主文件可能拿到半个 checkpoint 的损坏数据。

**快照是经过校验的**（内置子命令 `/app/comark-notepad backup`）。一个存在但从未被校验的备份，与一个已损坏的
备份，要到恢复那一刻才分得出来——那是最糟糕的发现时机。所以快照生成后会重新打开**快照文件**跑
完整的 `PRAGMA integrity_check`，并把快照里的每一行 `files` 与即将被打包的附件目录逐一比对。
任一环节不通过，脚本以非零码退出，整次备份失败，cron 日志里一眼可见：

| 退出码 | 含义 | 处置 |
|---|---|---|
| 0 | 快照完整，它引用的附件都在磁盘上 | 无 |
| 1 | 快照无法生成，或未通过完整性检查 | 库已损坏：按 §9「`database integrity check failed`」处理 |
| 2 | 快照完好，但线上库仍引用的附件在磁盘上丢失 | 检查数据卷；从上一份成功的备份补齐，或确认可舍弃后删除对应记录 |

> 快照生成之后、检查附件之前被用户**正常删除**的文件不算丢失（线上库已不再引用它），脚本只提示
> 一行、不失败——否则偶尔一次并发删除就会让当天的备份无故报错。

> **提示**：Rust 重写版将快照与校验内置为单一二进制子命令 `/app/comark-notepad backup` 与
> `/app/comark-notepad verify-restore`，不再依赖外部 Node.js / `better-sqlite3`；失败时通过 `EXIT` trap
> 清理 `/app/data/backups/` 下的暂存文件，只有校验通过的快照才会被拷出到宿主机 `backups/`。

### 恢复

首选脚本（**预校验归档与快照 → 停机 → 经临时容器挂载同一数据卷原子替换库与附件并统一属主权限 → 清理 WAL/SHM → 重启**，异常时自动回滚）：

```bash
./scripts/restore.sh <时间戳>
# BACKUP_DIR=/mnt/nas/notepad ./scripts/restore.sh 20260906-030000
```

> **为什么使用临时容器**：目标容器停机后无法调用 `docker exec`；若跳过清理 `-wal`/`-shm` 或由宿主机拷入 root 属主文件，重启后会发生 WAL 回放损坏或非 root 应用无权写入。`restore.sh` 通过只读网络隔离的临时容器挂载同一 `/app/data` 卷，调用 `/app/comark-notepad verify-restore` 完成数据库完整性、schema 与附件清单校验，并做归档安全检查（拒绝软/硬链接与越界路径）、属主修正、原子替换与 WAL 清理，并在失败时自动回滚至原数据。

手工等价操作：

```bash
docker compose stop comark-notepad

# 卷名带 compose 项目前缀，先确认实际名字
docker volume ls | grep notepad-data
VOLUME=<上一步查到的名字，如 comark-notepad_notepad-data>

docker run --rm -v "$VOLUME":/data -v "$PWD/backups":/backup alpine \
  sh -c 'cp /backup/<时间戳>.db /data/store.db && rm -f /data/store.db-wal /data/store.db-shm'

# 需要时一并恢复上传文件
docker run --rm -v "$VOLUME":/data -v "$PWD/backups":/backup alpine \
  sh -c 'rm -rf /data/files && tar xzf /backup/<时间戳>-files.tgz -C /data'

docker compose start comark-notepad
```

> 替换 `store.db` 后**必须删除 `-wal` / `-shm` 文件**，否则 SQLite 会用旧的 WAL 覆盖新数据。

### 恢复演练说明

备份 → 清空 → 恢复 → 验证闭环覆盖以下核心校验项：

1. **事务一致性** — 服务器运行中通过 SQLite online backup API 取快照；快照之后的写入不会出现在
   恢复结果中——快照是事务一致点。
2. **文件完整** — 上传附件恢复后字节数与库内 `files.size` 记录精确一致（由 `verify-restore` 强制校核）。
3. **FTS 可用** — 启动时自动从恢复库重建索引，搜索立即可用。
4. **健康探针** — 恢复实例 `/api/health/ready` 返回 200（`pads`/`files` 计数正确）。

> 演练教训（已写进脚本）：快照先落在数据卷的 `data/backups/` 里，必须**拷出到宿主机备份目录**
> 之后才敢对卷做任何破坏性操作——`backup.sh` 已含这一步，`restore.sh` 则要求备份目录独立于数据卷。

### 一键真实容器演练（CI 同款）

```bash
./scripts/backup-drill.sh
```

脚本会起一套隔离项目名的临时 Compose 应用实例与数据卷（不影响线上容器与卷），自动执行：**造数据（写入正文、标题、写权限凭证、上传附件） → 跑 `backup.sh` → 篡改数据并释放写权限 → 跑 `restore.sh` → 等待 `/api/health/ready` → 校验恢复后正文、标题、附件字节一致且恢复后可继续写入与上传**，结束后自动清理临时容器、卷与镜像。GitHub Actions CI 的 `backup-restore` 任务每次推送都会执行此脚本。

公网上线前仍建议在**自己的部署环境**跑一次完整备份与恢复核对（`./scripts/backup.sh` → `./scripts/restore.sh <stamp>` → 核对正文/文件/搜索）。cron 定时与异地拷贝（备份目录同步到另一台机器/对象存储）属运营侧配置，脚本不覆盖。

---

## 6. 日志与监控

```bash
docker compose logs -f comark-notepad      # 实时日志
docker compose logs --tail=200 caddy       # 反代日志
docker compose logs --since 1h comark-notepad
```

- 生产环境（`NODE_ENV=production`）输出 **JSON 结构化日志**（`tracing`），便于接入 Loki / Vector / ELK。
- 日志级别由 `.env` 的 `LOG_LEVEL` 控制（默认 `info`；排障时临时设 `debug`），设置 `RUST_LOG` 时优先使用 `RUST_LOG` 过滤表达式。
- **访问日志**记录 `method / path / status / 耗时 / IP`；`4xx` 记 warn、`5xx` 记 error。
  健康检查请求不记录，避免 30 秒一次的探测刷屏。
- 敏感头（`cookie`、`authorization`、`x-pad-token`）在日志中自动脱敏为 `[REDACTED]`。
  Pad 解锁 token 走 `X-Pad-Token` 头，一旦被打印就等于泄露长期凭证。
- 日志已配置滚动（单文件 10MB、最多 3 份），防止占满磁盘。

关注的关键信号：

```bash
# 5xx 错误
docker compose logs comark-notepad | grep '"status":5'
# 启动配置告警
docker compose logs comark-notepad | grep -i 'warn'
```

---

## 7. 资源占用调优

默认配置的内存预算（`docker-compose.yml`）：

| 用途 | 上限 |
|---|---|
| 容器总内存 `mem_limit` | 1024 MB |
| 主进程（Rust 服务） | 常驻低占用，无需 `NODE_OPTIONS` |
| 转换子进程 `convert-worker` | 2 并发 × (`CONVERT_WORKER_HEAP_MB=256` MB + 128 MB `RLIMIT_AS` 余量) |
| 运行态、SQLite | 余量 |

**转换内存是峰值大户**。每个转换任务都在独立的 `comark-notepad convert-worker` 子进程中执行（Unix 下通过 `RLIMIT_AS` 限制虚拟地址空间，超时即 `kill_on_drop` 强杀回收），避免单次异常转换拖垮主服务或造成内存驻留。

```
峰值 ≈ 主服务常驻内存 + CONVERT_MAX_CONCURRENT × CONVERT_WORKER_HEAP_MB (+ 子进程余量)
```

调节规则：**提高并发前，先按同样的倍数提高 `mem_limit`**。
代码默认是 3 并发 × 512MB，对小机器过于激进，故 compose 里调低为 2 并发 × 256MB。

小内存机器（总内存 1GB）建议：

```yaml
mem_limit: 512m
environment:
  CONVERT_MAX_CONCURRENT: "1"
  CONVERT_WORKER_HEAP_MB: "192"
```

观察实际占用：

```bash
docker stats comark-notepad
docker compose logs comark-notepad | grep -i 'oom\|convert'
```

> 若容器被 OOM killer 杀掉（ExitCode 137），优先下调 `CONVERT_MAX_CONCURRENT` 与 `CONVERT_WORKER_HEAP_MB`，而不是一味加内存。

---

## 8. 安全加固清单

`docker-compose.yml` 已启用：

- `read_only: true` —— 根文件系统只读，仅 `/app/data`（卷）与 `/tmp`（tmpfs）可写
- `cap_drop: [ALL]` —— 丢弃全部 Linux capabilities
- `no-new-privileges:true` —— 禁止提权
- `init: true` —— 正确回收僵尸进程、转发 SIGTERM
- 应用**不发布宿主机端口**，Caddy 是唯一入口

建议另外做到：

- [ ] `.env` 权限 600，且不进版本库
- [ ] 服务器防火墙只放行 22 / 80 / 443（不要用 compose 把 8000 暴露到公网）
- [ ] 设置 `ADMIN_TOKEN` 以便应急管理
- [ ] `TRUST_PROXY_HOPS=1`（已在 compose 设置）；若置 0，限流与每 IP 的 WebSocket 上限
      会把所有用户算成同一个 IP
- [ ] 定期 `docker compose pull caddy`（`docker-compose.yml` 已默认固定 Caddy 镜像 digest）

### 公网团队写权限门控（WRITE_ACCESS_MODE=gated）

未配置该变量时运行时默认回退为 `open`（适用于单人或纯局域网开发）；`.env.example` 已默认设为 `gated`，此时除管理面与撤回自己邀请（`DELETE /api/invitations/:token`）外的全部 14 条 HTTP 写路径及 WS `patch` 均会拦截无授权请求：

| 层级 | 获得方式 | 有效期 | 权限 |
| --- | --- | --- | --- |
| 访客 Reader | 打开页面自动注册 | 会话期 | 读取有权限 Pad、下载、搜索、解锁加密 Pad |
| 持令写 Writer | 兑换团队口令 | 默认 7 天（滑动续期） | 全部写操作 |
| 信任成员 Trusted | 管理员授予 | 永久（可撤销） | 全部写操作，无需口令 |
| 管理员 Admin | `X-Admin-Token` 请求头 | — | 以上全部 + 成员管理 |

| 环境变量 | 默认 | 说明 |
| --- | --- | --- |
| `WRITE_ACCESS_MODE` | 运行时 `open` / `.env.example` `gated` | `open` \| `gated`，公网部署应保持 `gated` |
| `WRITE_PASSPHRASES` | 无 | `口令[:天数]`，逗号分隔；`:0` 使用默认 TTL |
| `WRITE_GRANT_TTL_DAYS` | `7` | 口令兑换有效期（天） |
| `WRITE_GRANT_RENEW_THRESHOLD_DAYS` | `5` | 剩余少于此天数自动续满 |
| `ADMIN_TOKEN` | 无 | 管理员令牌（与成员口令均使用常量时间比对） |

- **设计要点**：`POST /api/pads/:id/unlock` 归为只读解锁，允许访客查看已知口令的加密 Pad；WebSocket 握手不传 `X-Admin-Token`，管理员编辑时在成员面板为自己授予 Trusted 权限即可；公网轻量服务器（约 5 人团队 + 100MB 附件）参考 2C4G 与 5–10Mbps 上行带宽，国内服务器配合自定义域名需提前完成 ICP 备案（或使用免备案海外地域节点）。
- **容量与 PWA 说明**：`MAX_PADS` 支持按实例调大（默认 `50`，硬上限 `500`，回收站上限随之扩大为 `2 × MAX_PADS`，调大前请预留充足磁盘与快照空间）；公网通过 Caddy 自动签发 HTTPS 后可直接安装桌面/移动端 PWA，且 Service Worker（`/sw.js`）严格跳过 `/api/*` 与加锁手记，不会在离线缓存中留存受保护内容。

---

## 9. 故障排查

| 现象 | 原因与处理 |
|---|---|
| `/api/health/ready` 返回 503，日志有 `SQLite integrity check FAILED` | 数据库损坏。实例进入**只读降级**：读照常、所有写请求返回 503（`DB_INTEGRITY`）、WS 补丁被拒（关闭码 1013），不再往坏库里写。**不要重启硬扛**——重启不会修复；按 §5 从最近一份**校验通过**的备份恢复 |
| 备份日志出现 `backup failed, continuing` 或备份退出码非 0 | 检查容器内 `/app/comark-notepad backup` 输出（退出码 1 表示快照生成或完整性失败，2 表示附件缺失） |
| 反向代理后面全站最多只有 10 个并发连接，第 11 个被拒（WS 关闭码 1013） | WebSocket 握手未读取代理头时所有连接都算作代理自己。确认 `TRUST_PROXY_HOPS=1` |
| 登录后无反应 / 反复回登录态 | `PUBLIC_ORIGIN` 是 `http://` 但站点是 https，或反之。Cookie 带 `Secure`，必须 https；启动日志会有告警 |
| 所有人共用一个限流额度 | `TRUST_PROXY_HOPS` 为 0。设为 1（反代一跳）；HTTP 限流与每 IP 的 WebSocket 上限都依赖它 |
| 容器反复重启 | 看 `docker compose logs`。存活探针不查库，所以重启通常是进程崩溃（如 OOM，ExitCode 137） |
| 上传大文件被拒 | Caddyfile 的 `request_body.max_size` 需 ≥ `CONVERT_MAX_BYTES`（默认 100MB） |
| 转换时报「Too many conversions」 | 并发达 `CONVERT_MAX_CONCURRENT` 上限，属正常限流，稍后重试或调大并发 |
| 容器起不来且报只读文件系统错误 | `read_only: true` 与新写入路径冲突。可临时注释该行定位，并补一条 tmpfs |
| 证书签发失败 | 80 端口未放行，或 DNS 未指向本服务器。查看 `docker compose logs caddy` |

---

## 10. 附：非 Docker（systemd）部署

若不用容器：

```bash
cargo build --release --locked
```

`/etc/systemd/system/comark-notepad.service`：

```ini
[Unit]
Description=Collab Notepad
After=network.target

[Service]
Type=simple
User=notepad
WorkingDirectory=/srv/comark-notepad
EnvironmentFile=/srv/comark-notepad/.env
ExecStart=/srv/comark-notepad/target/release/comark-notepad
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now comark-notepad
```

此时仍需 Caddy/Nginx 做 TLS 与反代，并设 `TRUST_PROXY_HOPS=1`；若工作目录不在仓库根目录，请同时设置 `PUBLIC_DIR`。
