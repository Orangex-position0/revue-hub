# Roadmap

## Phase 1: Internal Team AI Gateway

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

## Phase 2: AI Infra Differentiators

Goal: move beyond a proxy and show AI infrastructure engineering depth.

- Hard budget enforcement for virtual keys and teams.
- Token-per-minute and team-level rate limits.
- Route attempt logs for fallback diagnosis.
- Explicit stream interruption policy and admin visibility.
- Model aliases for migration and compatibility use cases.
- Central credential references and secret manager integration.
- Health-check driven routing.
- Provider cooldown and circuit breaker behavior.
- Team budget and rate limiting.
- Provider adapter for Anthropic or Gemini.
- Native provider adapters beyond `openai-compatible`.
- Additional OpenAI-compatible endpoints such as responses and embeddings.
- MCP gateway path.
- Prompt audit and policy hooks.
- Opt-in prompt and response content capture.
- Model-specific tokenizer and cost calculator.
- Pricing table and money-based spend reporting.
- Semantic cache, only after usage logs show repeated requests.
- Configuration reload or control-plane driven route updates.
- Config import/export or GitOps-style reconciliation.
- Durable async recording with outbox, retry, and dead-letter handling.
- Redis pub/sub or versioned invalidation for immediate key cache updates.
- Optional SQLite demo mode, only if zero-dependency demos become important.

## Deferred

- Complex RBAC.
- User login, sessions, OAuth, and password management.
- Organization hierarchy.
- Dedicated environment resources.
- Plugin marketplace.
- Full billing system.
- Desktop application shell.

These are not needed to prove the gateway design.
