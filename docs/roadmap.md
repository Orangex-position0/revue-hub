# Roadmap

## v0.1.0: Internal Team AI Gateway

Goal: ship a working Rust gateway that a team can put in front of LLM providers.

### Backend

- Create an `axum` HTTP server.
- Load typed application configuration from TOML and environment variables.
- Implement `POST /v1/chat/completions`.
- Support OpenAI-compatible request and response shapes.
- Proxy streaming and non-streaming responses.
- Allow streaming fallback only before the first upstream chunk reaches the caller.
- Add virtual key authentication.
- Support configurable Virtual Key cache mode: `off`, `local`, or `redis`.
- Store virtual key hashes and display prefixes, never reusable plaintext keys.
- Enforce virtual key requests-per-minute rate limits.
- Support configurable Rate Limit mode: `local` or `redis`.
- Route logical model names to provider deployments.
- Add one fallback target per logical model.
- Record request usage and failures.
- Run request logs, usage updates, and metrics enrichment as best-effort async post-response work.
- Expose Prometheus metrics.

### Storage

- Use PostgreSQL as the MVP database.
- Provide Docker Compose with PostgreSQL and Redis for local development.
- Use seed config only for bootstrap; PostgreSQL is the runtime source of truth.
- Store providers, models, virtual keys, routing rules, and request logs.
- Keep secrets out of logs and API responses.
- Store provider secret environment variable names, not provider secret values.

### Admin Console

- Dashboard: traffic, latency, error rate, and spend/token summary.
- Protect admin APIs and pages with a single admin token.
- Apply input validation and coarse rate limiting to all admin routes.
- Models: logical model mappings and fallback targets.
- Keys: virtual keys, owners, status, and budget fields.
- Requests: recent calls, status, latency, model, provider, and error summary.
- Defer team membership and user account management.

### Verification

- Add one integration check for non-streaming proxy behavior.
- Add one streaming smoke check.
- Add one auth rejection check.

## v0.2.0: OpenAI-Compatible Gateway Hardening

Goal: turn the MVP gateway into a more complete OpenAI-compatible internal gateway before adding heavier product surfaces.

### P0: Completed For v0.2.0

Implemented through the split GitHub issues #3 through #10 under the umbrella spec issue #2.

- [x] API: add `GET /v1/models` for SDKs, admin tools, and client compatibility.
- [x] Provider and routing: keep `openai-compatible` as the primary provider kind.
- [x] Provider and routing: add explicit provider kind metadata for future adapters.
- [x] Provider and routing: add provider connectivity tests from the Admin API.
- [x] Provider and routing: store the latest provider test status, message, latency, and tested time.
- [x] Virtual keys: enforce hard virtual key token budgets with a `429` response when the budget is exhausted.
- [x] Virtual keys: add token-per-minute limits for virtual keys.
- [x] Virtual keys: add virtual key expiration.
- [x] Request logs: add pagination.
- [x] Request logs: add filters for time range, virtual key, provider, model, status code, and error code.
- [x] Request logs: add trace IDs and trace-id lookup.
- [x] Request logs: record whether a request was streaming.
- [x] Request logs: record attempt count and retry/fallback status.
- [x] Admin Console: build an embedded Web Admin Console with Vite, React, and TypeScript.
- [x] Admin Console: keep frontend source under an admin web directory and production deployment as one gateway service.
- [x] Admin Console: serve the built admin web assets from the Rust/Axum gateway under `/admin`.
- [x] Admin Console: use a Vite dev server only for local frontend development.
- [x] Admin Console: add an Admin Token sign-in page backed by a server-side Admin Session.
- [x] Admin Console: store the Admin Session in an `HttpOnly` cookie and add sign-out.
- [x] Admin Console: keep the first management surface as an operations console, not a team member self-service portal.
- [x] Admin Console: cover the existing Admin API first: dashboard, providers, models, deployments, virtual keys, request logs, and metrics.
- [x] Admin Console: add a models list view backed by `GET /v1/models`.
- [x] Admin Console: add provider test actions and result display.
- [x] Admin Console: add request log filters, pagination, and detail view.
- [x] Admin Console: add virtual key usage and remaining-budget display.
- [x] Usage: keep provider-reported usage as the source of truth when available.
- [x] Safety: keep prompt and response content capture opt-in only.

### P1: Should Have If P0 Lands Cleanly

- [ ] API: add `POST /v1/embeddings` for common retrieval and evaluation workloads.
- [ ] API: add `POST /v1/responses` after `chat/completions` routing and logging are stable.
- [ ] Provider and routing: support provider-level and deployment-level access constraints for virtual keys when model-level access is too broad.
- [ ] Provider and routing: add model aliases for migration and client compatibility use cases.
- [ ] Provider and routing: add health-check driven routing once provider tests show enough signal.
- [ ] Request logs: add route attempt logs for fallback diagnosis.
- [ ] Request logs: add explicit stream interruption policy and admin visibility.
- [ ] Observability: add channel/provider, virtual key, model, and daily token aggregates.
- [ ] Safety: add request-side secret and credential leak scanning.
- [ ] Safety: record prompt audit findings in request logs without storing full prompt content by default.
- [ ] Safety: add audit-only safety mode before adding redact or block modes.
- [ ] Cost: add model-specific tokenizer and cost calculator.
- [ ] Cost: add pricing table and money-based spend reporting.
- [ ] Cost: add fallback token estimation only for providers that do not return usage.
- [ ] Operations: add config import/export for gateway resources.

### P2: Later Or Only With Strong Signal

- [ ] Provider and routing: add provider cooldown and circuit breaker behavior after fallback failures are observable.
- [ ] Provider and routing: add central credential references and secret manager integration.
- [ ] Virtual keys: add Redis pub/sub or versioned invalidation for immediate key cache updates.
- [ ] Teams: add team budget and team-level rate limiting after teams become active domain objects.
- [ ] Safety: add response scanning only if request-side scanning proves useful and latency remains acceptable.
- [ ] Safety: add prompt policy hooks after the audit data shows repeated policy needs.
- [ ] Admin Console: add settings for host, port, retry behavior, and safety mode only when they need runtime control.
- [ ] Operations: add GitOps-style reconciliation only after import/export stabilizes.
- [ ] Operations: add control-plane driven route reloads without process restart.
- [ ] Operations: add durable async recording with outbox, retry, and dead-letter handling.
- [ ] Operations: add optional SQLite demo mode only if zero-dependency demos become important.
- [ ] Provider adapters: add an Anthropic or Gemini adapter only after a real client or provider requires protocol conversion.
- [ ] Provider adapters: add native provider adapters beyond `openai-compatible` only when passthrough compatibility is insufficient.

### Deferred From v0.2.0 Unless Required

- [ ] Image, audio, and legacy completions endpoints.
- [ ] Tauri, separate frontend deployment, full user accounts, and RBAC.
- [ ] MCP gateway path.
- [ ] Semantic cache, only after usage logs show repeated requests.
- [ ] RAG or knowledge base features.
- [ ] Local AI tool configuration writers.

## v0.3.0: Request Log Sorting Experience

Goal: extend Request Log querying with explicit sorting controls after the v0.2.0 pagination and filter API is stable.

### P0: Must Have For v0.3.0

- [ ] Request logs: add explicit sorting parameters after the default `created_at desc, id desc` ordering proves stable.

### P1: Should Have If P0 Lands Cleanly

- [ ] Admin Console: evaluate and introduce `shadcn/ui` only after the React shell and read-only management views need repeated forms, dialogs, filters, or richer interaction patterns.

## Deferred

- Complex RBAC.
- User account login, user sessions, OAuth, and password management.
- Organization hierarchy.
- Dedicated environment resources.
- Plugin marketplace.
- Full billing system.
- Desktop application shell.

These are not needed to prove the gateway design.
