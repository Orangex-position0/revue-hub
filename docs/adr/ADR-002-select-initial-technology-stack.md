---
编号: ADR-002
标题: Select Initial Technology Stack For v0.1.0
状态: Proposed
日期: 2026-07-25
作者: Revue Hub team
最后修改: 2026-07-25
supersedes:
superseded_by:
---

# ADR-002：Select Initial Technology Stack For v0.1.0

## 上下文

Revue Hub v0.1.0 is an internal team AI Gateway. The first implementation should prove the hot request path: authentication, routing, proxying, streaming, fallback, usage records, logs, and metrics.

Current constraints:

- Team size: small project team, so the stack should stay boring and well-supported.
- Technology stack: Rust 2024 edition, stable toolchain, async HTTP server.
- Time pressure: the first milestone should produce a demoable gateway before broad provider coverage.
- Performance requirement: support concurrent LLM requests and streaming responses without a complex runtime model.

## 决策

We will use this initial stack:

- Runtime and HTTP server: `tokio` and `axum`.
- Outbound provider calls: `reqwest`.
- Middleware: `tower-http`.
- Serialization: `serde` and `serde_json`.
- Persistence: `sqlx` with PostgreSQL for v0.1.0.
- Errors: `thiserror` for typed errors and `anyhow` for application startup wiring.
- Observability: `tracing`, `tracing-subscriber`, and Prometheus-style metrics in the gateway layer.
- IDs and time: `uuid` and `time`.
- Admin console: React + Vite + TypeScript, added after the first backend API shape is stable.

v0.1.0 will not add a frontend package manager, ORM layer, OpenAPI generator, background job framework, or plugin framework yet.

## 后果

Positive:

- `tokio`, `axum`, and `reqwest` are enough for a small async streaming gateway without extra framework weight.
- PostgreSQL matches the intended team gateway and LiteLLM-like operating model.
- Docker Compose keeps local development practical without weakening the production-shaped design.
- Delaying frontend setup avoids changing two moving targets while the backend API is still forming.

Negative/neutral:

- Local development requires Docker or a local PostgreSQL instance.
- `sqlx` migrations and compile-time query checks add setup work once schemas exist.
- Adding the admin console later means the first backend milestone must keep API design clean enough for UI use.
- Provider abstractions must stay small at first to avoid building a generic SDK too early.

## 替代方案

- **SQLite for v0.1.0**
  - 优点：simplest local setup and easy demo reset.
  - 缺点：weaker fit for concurrent request logging, hard budget enforcement, and production-shaped team gateway deployment.
  - 不选原因：the project should look and behave like internal AI infrastructure, and Docker Compose is enough to keep local PostgreSQL setup manageable.

- **Actix Web**
  - 优点：mature Rust web framework with strong performance.
  - 缺点：the project does not need its extra framework surface for the first gateway path.
  - 不选原因：`axum` fits the Tower ecosystem and keeps handler/middleware composition simple.

- **Full frontend first**
  - 优点：portfolio demos look polished earlier.
  - 缺点：backend API churn would force repeated UI rewrites.
  - 不选原因：the gateway data plane should stabilize before the admin console is built.

## 撤销条件

When any of the following conditions appear, this decision should be reviewed:

- Docker-based local development becomes unacceptable for the target demo workflow.
- PostgreSQL setup cost blocks basic project contribution.
- Admin console work starts and the backend has no stable management API shape.
- A required provider integration cannot be represented cleanly through the current `reqwest` adapter approach.

## 变更历史

| 日期 | 变更类型 | 原因 | 操作人 |
|------|---------|------|--------|
| 2026-07-25 | 创建 | 记录初始技术栈选择 | Revue Hub team |
