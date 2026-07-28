---
编号: ADR-001
标题: Position Revue Hub v0.1.0 As An Internal Team AI Gateway
状态: Proposed
日期: 2026-07-25
作者: Revue Hub team
最后修改: 2026-07-25
supersedes:
superseded_by:
---

# ADR-001：Position Revue Hub v0.1.0 As An Internal Team AI Gateway

## 上下文

Revue Hub v0.1.0 is starting from a minimal Rust project skeleton. The project needs a clear direction before backend modules, APIs, and admin pages are added.

The intended user is an internal engineering team that wants one controlled entry point for AI calls. The project should demonstrate Rust backend ability and AI infrastructure design, not only reproduce a local desktop gateway.

Current constraints:

- Team size: small project team, optimized for portfolio delivery and maintainability.
- Technology stack: Rust backend with async HTTP; initial choices should stay compatible with `tokio`, `axum`, `reqwest`, `tracing`, and Prometheus-style metrics.
- Time pressure: first milestone should be demoable before broad provider coverage.
- Performance requirement: keep the hot request path suitable for concurrent streaming LLM traffic; exact QPS targets will be set after the v0.1.0 path exists.

## 决策

We will position Revue Hub v0.1.0 as an internal team AI Gateway.

Specifically:

- Use WaLiAPI as a feature reference, not as a product shape to clone.
- Use LiteLLM, Kong AI Gateway, and Envoy AI Gateway as architecture references.
- Split the system into a data plane and a control plane.
- Make the data plane responsible for authentication, routing, proxying, streaming, fallback, audit records, logs, and metrics.
- Make the control plane responsible for admin pages and management APIs for models, providers, virtual keys, routing rules, and request review.
- Build v0.1.0 around OpenAI-compatible chat completions, virtual keys, routing, fallback, usage records, metrics, and a small admin console.

v0.1.0 will not include MCP gateway support, semantic cache, complex RBAC, plugin systems, or a desktop application shell.

## 后果

Positive:

- The project has a clearer resume story: a Rust AI infrastructure gateway for team governance and observability.
- The backend can show meaningful Rust capabilities: async HTTP, streaming, concurrency, routing, error handling, metrics, and persistence.
- The admin console makes the project easier to demo and understand.
- The WaLiAPI feature list can still inform useful product workflows without forcing a desktop-first implementation.

Negative/neutral:

- v0.1.0 is larger than a pure command-line or config-only proxy because it includes a control plane.
- Provider coverage must be intentionally limited in v0.1.0, or routing and admin work will stall.
- Data-plane/control-plane separation adds some design overhead even in a small repository.
- Some advanced AI gateway features must be deferred until the basic request path is stable.

## 替代方案

- **Clone a desktop-style gateway**
  - 优点：feature scope is easier to see from WaLiAPI.
  - 缺点：desktop UI work can dominate the project and hide backend infrastructure value.
  - 不选原因：the target is a resume-grade Rust backend and AI Infra project, not a desktop app clone.

- **Build only a minimal OpenAI proxy**
  - 优点：fastest path to a working server.
  - 缺点：does not show team governance, routing, audit, or control-plane design.
  - 不选原因：too small to support the intended internal team gateway positioning.

- **Build a full LiteLLM replacement**
  - 优点：broad provider support and rich gateway features would be impressive.
  - 缺点：too large for v0.1.0 and likely to dilute implementation quality.
  - 不选原因：the first milestone should prove the core gateway path before broad compatibility.

## 撤销条件

When any of the following conditions appear, this decision should be reviewed:

- The project no longer needs a team-facing admin console.
- v0.1.0 cannot ship a working `/v1/chat/completions` proxy, virtual key auth, and request audit path within the first milestone.
- Real usage requires desktop-local workflows more than shared team access.
- Provider compatibility becomes more important than gateway governance, making a LiteLLM-compatible plugin strategy the primary goal.

## 变更历史

| 日期 | 变更类型 | 原因 | 操作人 |
|------|---------|------|--------|
| 2026-07-25 | 创建 | 首次记录项目定位 | Revue Hub team |
