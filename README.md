# Revue Hub

Revue Hub is a Rust-based AI Gateway for internal teams. It provides one controlled entry point for LLM calls, covering unified API access, model routing, virtual keys, usage auditing, and observability.

## Positioning

This project is not a desktop gateway clone. WaLiAPI is used as a feature reference, while LiteLLM, Kong, and Envoy are used as architecture references.

The goal is to build a resume-grade AI infrastructure backend that demonstrates:

- Rust async HTTP services with `tokio` and `axum`
- streaming proxy behavior for chat completions
- provider routing, fallback, and health-aware traffic control
- team-facing access control through virtual keys
- usage tracking, structured logs, and Prometheus metrics
- PostgreSQL-backed gateway state and audit data
- a lightweight admin console for day-to-day gateway operations

## v0.1.0 Scope

v0.1.0 focuses on the smallest useful team gateway:

- OpenAI-compatible `POST /v1/chat/completions`
- streaming and non-streaming response proxying
- virtual key authentication
- model-to-provider routing from configuration or database state
- fallback to a secondary deployment when the primary provider fails
- request audit records: team, key, model, provider, latency, status, token usage
- Prometheus metrics and structured tracing logs
- admin pages for dashboard, models, keys, and requests

## Out Of Scope For v0.1.0

- full multi-tenant organization hierarchy
- semantic cache
- prompt policy engine
- MCP gateway
- plugin marketplace
- every LLM provider adapter
- complex RBAC

These can be added after the core gateway path is stable.

## Architecture Direction

Revue Hub will use a control-plane/data-plane split:

- **Data plane**: hot request path for auth, routing, proxying, streaming, fallback, and metrics.
- **Control plane**: admin UI and management APIs for models, providers, virtual keys, routing rules, and usage review.

This keeps the request path small while still making the project visible and usable as a portfolio system.

## Roadmap

See [docs/roadmap.md](docs/roadmap.md).

## Local Development

Start PostgreSQL and Redis:

```powershell
docker compose up -d
```

Run the gateway:

```powershell
$env:REVUE_HUB_ADMIN_TOKEN="change-me-local-admin-token"
cargo run
```

The default configuration lives in [config/default.toml](config/default.toml). Environment values from [.env.example](.env.example) can override the TOML defaults.

### Mock OpenAI E2E

Use the mock provider when you want to test the gateway without a real OpenAI API key.

Start PostgreSQL and Redis:

```powershell
docker compose up -d
```

Start the mock OpenAI-compatible provider:

```powershell
.\scripts\mock-openai.ps1
```

Start Revue Hub in another PowerShell:

```powershell
$env:REVUE_HUB_CONFIG="config/mock.toml"
$env:REVUE_HUB_ADMIN_TOKEN="change-me-local-admin-token"
$env:MOCK_OPENAI_API_KEY="mock-key"
$env:NO_PROXY="127.0.0.1,localhost"
cargo run
```

Open `http://127.0.0.1:3000/admin`, enter the Admin Token, create a Virtual Key for `gpt-4o-mini`, and call the gateway with the returned plaintext key:

```powershell
curl.exe http://127.0.0.1:3000/v1/chat/completions `
  -H "Authorization: Bearer rh_test_xxxxx" `
  -H "Content-Type: application/json" `
  -d '{\"model\":\"gpt-4o-mini\",\"messages\":[{\"role\":\"user\",\"content\":\"Say hello in one short sentence.\"}]}'
```

## Architecture Decisions

- [ADR-001: Position Revue Hub v0.1.0 As An Internal Team AI Gateway](docs/adr/ADR-001-position-internal-team-ai-gateway.md)
- [ADR-002: Select Initial Technology Stack For v0.1.0](docs/adr/ADR-002-select-initial-technology-stack.md)
- [ADR-003: Use Request Lifecycle Gateway Architecture For v0.1.0](docs/adr/ADR-003-use-request-lifecycle-gateway-architecture.md)
