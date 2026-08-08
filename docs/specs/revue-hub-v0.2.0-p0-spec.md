# Revue Hub v0.2.0 P0 Spec

## Problem Statement

Revue Hub v0.1.0 proves the core internal AI Gateway path, but operators still lack the hardening needed to run it confidently as a team-facing gateway. SDK compatibility is incomplete without a models endpoint, Provider health must be tested manually outside the system, Virtual Key governance has visible budget fields but not hard enforcement, Request Logs are too shallow for operational diagnosis, and the Admin Console is still too light for day-to-day operation.

The v0.2.0 P0 scope should make Revue Hub usable as a practical OpenAI-compatible internal gateway without turning it into a full SaaS control plane. It must improve compatibility, governance, observability, and the browser management surface while preserving the current domain boundaries: Virtual Keys remain the caller credential, Admin Token remains the management credential, Admin Session is only a browser convenience, and User accounts remain deferred.

## Solution

Deliver the P0 slice of v0.2.0 as a hardening release for the existing gateway. Add `GET /v1/models`, keep `openai-compatible` as the primary Provider Kind while making Provider Kind explicit metadata, add Provider connectivity testing and stored test results, enforce hard Virtual Key token budgets, add token-per-minute limits and Virtual Key expiration, extend Request Logs with pagination, filters, trace IDs, streaming and fallback metadata, and build an embedded React and TypeScript Admin Console.

The Admin Console is an operations console, not a team member portal. It is built as a web frontend, served by the existing Rust/Axum gateway in production, and developed with a Vite dev server locally. Sign-in uses the existing Admin Token to create a server-side Admin Session stored in an `HttpOnly` cookie. The first console version covers the existing Admin API plus the P0 additions needed for models, Provider tests, Request Logs, Virtual Key usage, budgets, and metrics.

## User Stories

1. As an application developer, I want `GET /v1/models`, so that OpenAI-compatible SDKs and tools can discover available logical Models.
2. As an application developer, I want model listing to return only Models the gateway exposes, so that clients do not depend on Provider-specific model names.
3. As an application developer, I want the models endpoint to use OpenAI-compatible response shape, so that existing clients can consume it with minimal custom code.
4. As a platform engineer, I want `openai-compatible` to remain the primary Provider Kind, so that v0.2.0 does not add protocol conversion before there is a real need.
5. As a platform engineer, I want Provider Kind stored as explicit metadata, so that future adapters can be added without reshaping existing Providers.
6. As an admin operator, I want to trigger a Provider connectivity test, so that I can validate an upstream before routing real traffic to it.
7. As an admin operator, I want Provider test results to include status, message, latency, and tested time, so that I can understand whether a Provider is usable.
8. As an admin operator, I want the latest Provider test result to be visible in the Admin Console, so that I do not need shell access to diagnose configuration mistakes.
9. As an admin operator, I want Provider tests to avoid exposing Provider Secrets, so that diagnostics do not leak credentials.
10. As a platform engineer, I want hard Virtual Key token budgets, so that one calling client cannot exceed its assigned token allowance.
11. As an application developer, I want exhausted budgets to return `429`, so that my client can treat the failure as a governance limit.
12. As a platform engineer, I want provider-reported Usage to remain the source of truth when available, so that budget enforcement is based on the best available data.
13. As a platform engineer, I want token-per-minute limits per Virtual Key, so that high-volume bursts can be controlled separately from request-per-minute limits.
14. As an application developer, I want token-per-minute limit failures to return `429`, so that rate and budget failures are predictable.
15. As a platform engineer, I want Virtual Key expiration, so that temporary application credentials can expire without manual cleanup.
16. As an application developer, I want expired Virtual Keys to be rejected, so that old credentials stop working at the gateway boundary.
17. As an admin operator, I want to see Virtual Key usage and remaining budget, so that I can manage client access before failures surprise users.
18. As an admin operator, I want paginated Request Logs, so that large log tables remain usable.
19. As an admin operator, I want Request Logs filtered by time range, Virtual Key, Provider, Model, status code, and error code, so that I can find relevant failures quickly.
20. As an admin operator, I want Request Logs searchable by trace ID, so that a support request can be tied to one gateway request.
21. As a platform engineer, I want Request Logs to record whether a request was streaming, so that streaming behavior can be diagnosed separately.
22. As a platform engineer, I want Request Logs to record attempt count and retry or fallback status, so that routing behavior is visible without full route attempt logs.
23. As an admin operator, I want Request Log detail view in the Admin Console, so that I can inspect one request without reading database rows.
24. As a platform engineer, I want prompt and response content capture to stay opt-in only, so that metadata observability does not become prompt retention by default.
25. As an admin operator, I want a browser Admin Console, so that I can operate the gateway without using curl for common workflows.
26. As an admin operator, I want Admin Token sign-in, so that the browser console does not require pasting the Admin Token into every request.
27. As an admin operator, I want Admin Session stored in an `HttpOnly` cookie, so that browser JavaScript does not need to hold the Admin Token.
28. As an admin operator, I want sign-out, so that I can end a browser management session.
29. As an admin operator, I want the Admin Console to show Dashboard, Providers, Models, Deployments, Virtual Keys, Request Logs, and Metrics, so that the main operations workflows are discoverable.
30. As an admin operator, I want Provider test actions in the Providers page, so that connectivity checks are part of normal management.
31. As an admin operator, I want Request Log filters and pagination in the console, so that operational diagnosis is usable from the browser.
32. As an admin operator, I want Virtual Key budget and usage fields in the console, so that governance state is visible where keys are managed.
33. As a platform engineer, I want the Admin Console served by the gateway in production, so that deployment remains one service.
34. As a frontend learner, I want the Admin Console built with React and TypeScript, so that the project can be used to learn a real frontend stack.
35. As a deployer, I want the Vite dev server only for local development, so that production does not require a separate frontend service.
36. As a reviewer, I want Tauri deferred, so that the gateway remains a server-side internal service rather than a local desktop product.
37. As a reviewer, I want full User accounts and RBAC deferred, so that v0.2.0 does not become a generic identity product.
38. As a reviewer, I want Provider adapters beyond OpenAI-compatible deferred, so that the release focuses on hardening the current adapter.
39. As a reviewer, I want money-based cost calculation deferred from P0, so that token governance can land before pricing accuracy is solved.
40. As a reviewer, I want semantic cache, RAG, MCP, and local tool config writers deferred, so that P0 stays focused on gateway operation.

## Implementation Decisions

- P0 is a hardening slice for the existing internal AI Gateway, not a full product expansion.
- `GET /v1/models` is part of P0 because it improves OpenAI-compatible client and tool compatibility.
- `POST /v1/responses`, `POST /v1/embeddings`, image, audio, and legacy completions remain outside P0.
- `openai-compatible` remains the primary Provider Kind.
- Provider Kind becomes explicit Provider metadata so future adapters can be introduced without changing the meaning of existing Providers.
- Provider connectivity tests are exposed through the Admin API and shown in the Admin Console.
- The latest Provider test result stores status, message, latency, and tested time.
- Provider test behavior must not expose Provider Secret values in responses or logs.
- Virtual Key hard token budget enforcement is added and returns `429` when exhausted.
- Token-per-minute limiting is added per Virtual Key and returns `429` when exceeded.
- Virtual Key expiration is added and expired keys are rejected before routing.
- Provider-reported Usage remains the source of truth when available.
- Prompt and response content capture remains opt-in only.
- Request Logs gain pagination, filters, trace IDs, streaming flag, attempt count, and retry or fallback status.
- Route Attempt Logs remain outside P0; P0 stores enough fallback summary data for common diagnosis.
- The Admin Console is an embedded Web Admin Console, not a desktop shell.
- The Admin Console uses Vite, React, and TypeScript.
- Frontend source is split from backend source, but production deployment remains one gateway service.
- The Rust/Axum gateway serves built Admin Console assets under `/admin`.
- Local frontend development may use a Vite dev server.
- Admin sign-in uses the existing Admin Token to create a server-side Admin Session.
- Admin Session is stored in an `HttpOnly` cookie and supports sign-out.
- Admin Session is not a User account, not OAuth, and not RBAC.
- The first Admin Console surface is an operations console, not a team member self-service portal.
- The first Admin Console covers Dashboard, Providers, Models, Deployments, Virtual Keys, Request Logs, and Metrics.
- Settings are not part of P0 unless a setting already needs runtime control.
- Tauri, separate frontend deployment, full User accounts, User sessions, OAuth, password management, and complex RBAC remain deferred.

## Testing Decisions

- Tests should verify external behavior at the highest useful seam and avoid asserting private implementation details.
- The primary backend seam is the Gateway HTTP seam: HTTP requests into the gateway should verify `GET /v1/models`, chat completion budget enforcement, token-per-minute enforcement, expired key rejection, and new Request Log metadata.
- The management seam is the Admin API HTTP seam: HTTP requests to admin routes should verify Provider connectivity tests, stored Provider test results, Request Log pagination and filters, trace ID lookup, and Virtual Key usage and budget fields.
- The frontend seam is a small Admin Web smoke seam: browser-level checks should verify sign-in, major navigation pages, Admin API calls, and sign-out.
- The schema seam is migration verification for added Provider test fields, Request Log fields, Virtual Key budget enforcement fields, token-per-minute fields, and expiration fields.
- Existing v0.1.0 integration patterns for proxy behavior, streaming behavior, and auth rejection should be reused where possible.
- New tests should prefer fake OpenAI-compatible upstreams over mocking internal Provider functions.
- Budget and token-per-minute tests should cover successful calls, limit-crossing calls, and `429` responses.
- Expiration tests should cover active, expired, and missing-expiration Virtual Keys.
- Request Log tests should assert metadata presence and prompt or response content absence by default.
- Provider test tests should cover success, upstream failure, timeout, and missing secret configuration without leaking secret values.
- Admin Session tests should verify that browser management can proceed with a session cookie and that sign-out invalidates the session.
- Admin Web tests should stay smoke-level for P0; component-level test suites can be added after the UI stabilizes.

## Out of Scope

- Implementing P1 or P2 roadmap items.
- `POST /v1/responses`.
- `POST /v1/embeddings`.
- Image, audio, and legacy completions endpoints.
- Native Anthropic, Gemini, or other non-OpenAI-compatible adapters.
- Provider cooldown, circuit breaker behavior, and health-check driven routing.
- Provider-level and deployment-level access constraints.
- Model aliases.
- Route Attempt Logs.
- Stream interruption policy beyond the P0 summary fields.
- Request-side secret scanning and policy hooks.
- Response scanning.
- Money-based cost calculation, pricing tables, and local tokenizer estimation.
- Config import/export and GitOps-style reconciliation.
- Durable async recording with outbox, retry, and dead-letter handling.
- SQLite demo mode.
- Tauri or any desktop application shell.
- Separate frontend deployment.
- Full User accounts, User sessions, OAuth, password management, team member portal, organization hierarchy, and complex RBAC.
- MCP gateway path, semantic cache, RAG, knowledge base features, and local AI tool configuration writers.

## Further Notes

Suggested GitHub issue title: `Spec: Revue Hub v0.2.0 P0 hardening`.

Suggested labels: `type:feature`, `status:ready-for-agent`, `priority:p0`, `area:backend`, `area:frontend`, `area:api`, `area:security`, `area:observability`, `area:docs`.

This spec is intentionally a P0 umbrella. Implementation should be split into smaller GitHub issues and PRs after the umbrella issue exists. A practical split is: models endpoint, Provider tests, Virtual Key budgets and limits, Request Log observability, Admin Session sign-in, and embedded React Admin Console.
