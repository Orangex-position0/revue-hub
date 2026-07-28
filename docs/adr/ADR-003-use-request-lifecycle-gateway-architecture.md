---
编号: ADR-003
标题: Use Request Lifecycle Gateway Architecture For v0.1.0
状态: Proposed
日期: 2026-07-28
作者: Revue Hub team
最后修改: 2026-07-28
supersedes:
superseded_by:
---

# ADR-003：Use Request Lifecycle Gateway Architecture For v0.1.0

## 上下文

Revue Hub v0.1.0 is an internal team AI Gateway. Its main complexity is the gateway request path: protocol entry, virtual key authentication, model access, rate limiting, routing, provider calls, streaming, fallback, request logs, and metrics.

Current constraints:

- Team size: small project team, so the architecture must be easy to navigate without a large framework template.
- Technology stack: Rust 2024 edition, `axum`, `tokio`, `reqwest`, `sqlx`, PostgreSQL, and tracing/metrics.
- Time pressure: v0.1.0 should remain demoable and should not become an architecture exercise.
- Performance requirement: the data plane must keep the hot path short, explicit, and testable.

The project has reviewed LiteLLM, API Gateway, Clean Architecture, and DDD trade-offs in `docs/gateway-architecture-study.md`.

## 决策

We will use a request lifecycle gateway architecture.

Specifically:

- Organize backend modules around gateway capabilities and request lifecycle stages.
- Use LiteLLM-style capability boundaries: HTTP entry, use case orchestration, auth, routing, provider adapter, storage, telemetry, and admin.
- Add a `config` module that loads TOML and environment-derived settings into a typed application configuration.
- Use Clean Architecture only for dependency direction and test seams.
- Use DDD primarily for ubiquitous language and bounded terms captured in `CONTEXT.md`.
- Keep the data plane more carefully separated than the control plane.
- Support a configurable virtual key cache mode: `off`, `local`, or `redis`; `redis` means local in-memory cache plus Redis plus PostgreSQL.
- Support configurable rate limit mode: `local` or `redis`; rate limiting cannot be disabled in v0.1.0.
- Keep response-critical decisions synchronous in the main request path, and move recording and observability work to asynchronous paths.
- Keep control-plane CRUD thin until rules become complex enough to justify deeper modules.
- Avoid complete DDD tactical patterns for v0.1.0.
- Avoid full Clean Architecture directory templates such as generic `domain/application/infrastructure/interfaces` layers.

Initial module direction:

- `app.rs`: application state assembly.
- `config.rs`: typed application configuration loaded from TOML and environment variables.
- `error.rs`: internal error model and HTTP error mapping support.
- `http`: `axum` routes, extractors, and response mapping.
- `usecases`: request lifecycle orchestration, starting with chat completion and admin operations.
- `auth`: admin token, virtual key authentication, key cache, model access, and rate limit decisions.
- `routing`: model deployment resolution, priority ordering, and fallback policy.
- `providers`: OpenAI-compatible upstream adapter.
- `storage`: PostgreSQL queries and persistence operations.
- `telemetry`: tracing, metrics, and request log write path.

Initial file tree:

```text
src/
  main.rs
  app.rs
  config.rs
  error.rs
  http/
    mod.rs
    chat.rs
    admin.rs
  usecases/
    mod.rs
    chat_completion.rs
    admin.rs
  auth/
    mod.rs
    admin_token.rs
    virtual_key.rs
    key_cache.rs
    model_access.rs
    rate_limit.rs
  routing/
    mod.rs
    resolver.rs
    fallback.rs
  providers/
    mod.rs
    openai_compatible.rs
  storage/
    mod.rs
    postgres.rs
  telemetry/
    mod.rs
    metrics.rs
    request_log.rs
```

Admin APIs also use the use case layer. Every admin route must pass a shared admin token check, input validation, and coarse rate limiting before changing gateway state.

v0.1.0 will not add aggregate roots, domain events, factories, repository traits for every table, provider plugin registries, or speculative organization/RBAC modules.

## 后果

Positive:

- The code structure mirrors the gateway request lifecycle, making the hot path easier to follow.
- Core rules such as model access, fallback policy, and streaming fallback boundaries can be tested away from HTTP details.
- Provider adapters act as an anti-corruption layer, keeping upstream protocol quirks out of routing rules.
- Async recording and observability reduce the chance that logging or metrics failures break successful LLM responses.
- Admin state changes have one consistent security entry point instead of scattering checks across handlers.
- The project can still use DDD language without paying the cost of full DDD tactical modeling.

Negative/neutral:

- The architecture relies on discipline instead of a rigid template to keep dependencies pointed inward.
- Some modules may start as single files and need to be split later as real complexity appears.
- Control-plane code may look less "pure" than data-plane code because CRUD paths stay intentionally thin.
- Async recording introduces eventual consistency for Request Logs and telemetry after a response is produced.
- Key revocation and model access updates may take up to the local cache TTL to take effect when cache mode is `local` or `redis`.
- Local rate limiting is single-instance only and is not accurate across multiple gateway replicas.
- Future multi-provider and policy features may require adding ports or traits that are not present in v0.1.0.
- The v0.1.0 admin security model is still a shared-token model, not per-user accountability.

## 替代方案

- **Full Clean Architecture template**
  - 优点：dependency direction is explicit and familiar to many backend developers.
  - 缺点：can create DTO, port, adapter, and use-case boilerplate before the project has enough behavior to justify it.
  - 不选原因：v0.1.0 needs a short gateway path, not a generic four-layer template.

- **Full DDD tactical architecture**
  - 优点：works well for domains with rich business rules, long-lived entities, aggregates, and complex invariants.
  - 缺点：AI Gateway v0.1.0 objects are mostly gateway resources, routing rules, and request-path decisions; tactical DDD would add ceremony.
  - 不选原因：Revue Hub needs DDD language and boundaries, not aggregate/factory/event patterns yet.

- **Flat feature modules only**
  - 优点：fastest to write at the start.
  - 缺点：fallback, provider errors, request logging, and auth decisions can spread across handlers as the gateway grows.
  - 不选原因：the project needs stable seams for hot-path behavior and testing.

## 撤销条件

When any of the following conditions appear, this decision should be reviewed:

- A module exceeds roughly 400 lines and mixes unrelated lifecycle stages.
- Fallback policy, model access, or provider error classification appears in more than one module.
- The project adds a second provider kind and the provider adapter seam is unclear.
- Team-level budget enforcement, policy engines, or complex RBAC introduce real domain invariants that justify local DDD tactical patterns.
- Tests must repeatedly bypass public module interfaces to verify gateway behavior.
- Async recording failures become important enough that the system needs durable background jobs or retry queues.
- Key revocation or permission updates must take effect immediately across nodes.

## 变更历史

| 日期 | 变更类型 | 原因 | 操作人 |
|------|---------|------|--------|
| 2026-07-28 | 创建 | 记录 Revue Hub v0.1.0 后端架构选择 | Revue Hub team |
| 2026-07-28 | 修改 | 将编排层命名从 gateway 调整为 usecases | Revue Hub team |
| 2026-07-28 | 修改 | 明确主请求路径同步、记录和可观测性异步 | Revue Hub team |
| 2026-07-28 | 修改 | 增加可配置 Virtual Key 缓存模式 | Revue Hub team |
| 2026-07-28 | 修改 | 增加可配置 Rate Limit 模式 | Revue Hub team |
| 2026-07-28 | 修改 | 增加 config 模块和 TOML 配置格式 | Revue Hub team |
| 2026-07-28 | 修改 | 明确 Admin API 统一安全前置条件 | Revue Hub team |
| 2026-07-28 | 修改 | 确认 v0.1.0 初始模块目录结构 | Revue Hub team |
