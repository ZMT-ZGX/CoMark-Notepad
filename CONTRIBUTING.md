# Contributing to CoMark-Notepad

感谢对 CoMark-Notepad 的关注！无论你是提交 Bug 反馈、修复缺陷、补充测试，还是优化文档与使用体验，都欢迎参与贡献。

## 本地开发环境

### 环境要求
- **Rust 工具链**：Rust stable（Edition 2021，可通过 `rustup` 安装；包含 `cargo`、`rustfmt` 与 `clippy`）
- **前端**：零构建原生 HTML / CSS / ES Modules，无需 Node.js 运行时即可开发和部署后端

### 启动与常用命令

```bash
# 开发模式运行
cargo run

# 构建并在本地运行生产产物
cargo build --release --locked
NODE_ENV=development PORT=8000 ./target/release/comark-notepad
```

## 设计与代码约束

1. **精简依赖原则**：服务端与前端核心能力（协作合并、校验、文档转换、PWA、编辑器工具栏等）优先使用标准库或现有 crate；新增依赖须在 PR 中说明理由、二进制体积及安全影响，并同步更新 `Cargo.lock`。
2. **Rust 后端与原生前端约束**：
   - `src/` 必须通过 `cargo fmt --check` 与 `cargo clippy --all-targets -- -D warnings`。
   - 前端模块位于 `public/app.js`、`public/js/*.js` 及 `public/sw.js`，保持零框架原生 DOM API，不引入构建工具或 CDN 外链。
   - WebSocket 连接关闭必须统一通过 `ClientHandle::safe_close()`、`send_and_close()` 或 `terminate()`（[src/ws/connections.rs](src/ws/connections.rs)），确保发送队列饱和时仍能可靠投递关闭信号且 reason 不超过 123 字节。
   - 新增任何写接口必须接入 `require_write_access` 写门控（现有 14 条 HTTP 写路径 + 1 条 WS `patch`；`DELETE /api/invitations/:token` 保持豁免）。
3. **测试先行与全量验证**：
   - 修复缺陷或新增功能需同步补充 Rust 集成/单元测试（`tests/*.rs`），并验证锁手记与写门控未授权场景零泄漏。
   - 涉及运维脚本（`scripts/*.sh`）需通过 `bash -n` 语法检查，条件允许时执行 `./scripts/backup-drill.sh`。

## 提交前本地检查清单

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cargo build --release --locked
bash -n scripts/*.sh
```

## 提交与 Pull Request 规范

- 提交信息采用简洁语义格式，例如：`<type>(<scope>): <description>`（如 `feat(convert): support ZIP64 archives`、`fix(ws): deliver write-denied before close`）。
- 每个 PR 尽量聚焦单一主题，并在描述中附上变动动机、测试覆盖范围与验证结果。
- 发现安全漏洞请勿提交公开 PR，请查阅 [SECURITY.md](SECURITY.md) 私密上报。
