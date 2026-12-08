# Contributing to CoMark-Notepad

感谢对 CoMark-Notepad 的关注！无论你是提交 Bug 反馈、修复缺陷、补充测试，还是优化文档与使用体验，都欢迎参与贡献。

## 本地开发环境

### 环境要求
- **Node.js**：`>= 22.3.0`（项目内置 `node --test` 与 `node:sqlite` / 原生运行特性）
- **包管理器**：`npm`（请使用仓库锁定的 `package-lock.json`）

### 启动与常用命令

```bash
# 安装依赖（含 Playwright 浏览器测试依赖）
npm install

# 开发模式（监听启动 TypeScript 服务端）
npm run dev

# 构建并在本地运行生产产物
npm run build
NODE_ENV=development PORT=8000 npm start
```

## 设计与代码约束

1. **零新增运行时依赖原则**：服务端与前端核心能力（协作合并、校验、PWA、编辑器工具栏等）优先采用零依赖或现有依赖实现；若确实需要新增 `dependencies`，请在 PR 中说明理由与体积/安全审计影响。
2. **TypeScript 与代码风格**：
   - `src/` 使用严格 TypeScript 编写，提交前必须通过 `npm run typecheck`、`npm run lint` 和 `npm run format:check`。
   - 前端模块位于 `public/app.js`、`public/js/*.js` 及 `public/sw.js`，同样受 ESLint（含 `no-undef` 与 `no-restricted-syntax` 安全规则）约束。
   - 严禁在 `src/` 其他文件中直接调用 `ws.close()`，所有连接关闭必须经过 `src/ws/close.ts` 的 `safeClose()`。
3. **测试先行与全量验证**：
   - 修复缺陷或新增功能需同步补充集成测试（`tests/*.test.js`）或端到端测试（`tests/e2e/*.spec.ts`）。
   - 加锁手记与写入门禁变更必须验证未授权场景零泄漏。

## 提交前本地检查清单

```bash
npm run format:check
npm run typecheck
npm run lint
npm audit --audit-level=high
npm test
npm run test:e2e
bash -n scripts/*.sh
```

## 提交与 Pull Request 规范

- 提交信息采用简洁语义格式，例如：`<type>(<scope>): <description>`（如 `feat(editor): add smart list continuation`、`fix(ws): preserve cursor on ot rebase`）。
- 每个 PR 尽量聚焦单一主题，并在描述中附上变动动机、测试覆盖范围与验证结果。
- 发现安全漏洞请勿提交公开 PR，请查阅 [SECURITY.md](SECURITY.md) 私密上报。
