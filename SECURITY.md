# Security Policy

## 支持的版本

当前仅对最新主版本提供安全更新与漏洞修复：

| 版本 | 支持状态 |
| --- | --- |
| 2.x (latest) | 支持 |
| 1.x | 历史版本（建议升级至 2.x） |
| < 1.0 | 不再支持 |

## 漏洞报告流程

如发现潜在安全漏洞（例如权限绕过、加锁手记信息泄漏、XSS、路径穿越、WebSocket/DoS 缺陷或配置安全问题），请勿直接在公开 Issue 中披露利用细节。

请通过以下任意私密渠道提交报告：
- **GitHub Security Advisories**：在仓库的 **Security → Advisories → Report a vulnerability** 页面私密提交。
- 若使用私有镜像部署，请联系对应仓库或运维负责人邮箱并标注 `[SECURITY] CoMark-Notepad`。

请在报告中尽量包含：
1. 漏洞类型与受影响版本 / Commit SHA；
2. 最小复现步骤、相关请求或配置条件；
3. 影响评估与可能的修复建议。

## 响应承诺

- **确认收到**：收到报告后 **72 小时内** 予以确认。
- **评估与进展**：确认可复现后，**7 个工作日内** 给出严重性评估与修复计划。
- **修复与致谢**：严重问题优先发布补丁版本；在用户同意的前提下，将在发布说明中致谢报告者。

## 核心安全边界摘要

CoMark-Notepad 默认面向局域网及受控小团队部署，设计上遵循以下防御约束：

- **写权限门禁（`WRITE_ACCESS_MODE=gated`）**：未持有写权限（口令兑换或管理员授权成员）的访客全局处于只读状态；WebSocket 与 HTTP 写入口共享同一权限校验（覆盖 14 条 HTTP 写路径与 WS `patch` 帧，撤回自己的邀请保持豁免）。
- **加锁手记零泄漏**：设密手记在未出示有效 `X-Pad-Token` 前，其正文、派生标题、文件夹归类、标签、置顶状态、附件列表、历史版本与全文检索命中均对未解锁请求严格隐藏，且绝不写入客户端离线存储或 Service Worker 缓存。
- **富文本与文件转换隔离**：Markdown 预览经 DOMPurify 严格清洗并限制 URI/属性；上传文件与 PDF/Office → Markdown 转换在独立的 Rust `comark-notepad convert-worker` 子进程中执行（Unix 下施加 `RLIMIT_AS` 内存限制，超时即 `kill_on_drop` 强杀回收），内置两层 ZIP/ZIP64 炸弹配额防护；客户端浏览器渲染 `iframe`/`script`/`svg` 等危险向量默认禁用。
- **协议与资源防护**：生产模式强制 `SESSION_SECRET`、HMAC Cookie、CORS/Origin 校验、分级速率限制（含 `RateLimit-Policy` / `Retry-After`）与 Per-IP WebSocket 连接上限（配合 `TRUST_PROXY_HOPS` 正确识别反代真实 IP），文件下载采用 MIME 白名单与 `Content-Security-Policy: sandbox` 隔离。
