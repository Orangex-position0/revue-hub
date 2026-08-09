# Revue Hub

[中文](README.zh-CN.md)

Revue Hub is a Rust-based AI Gateway for internal teams. It provides one controlled entry point for LLM calls, with OpenAI-compatible chat completions, virtual keys, model routing, usage records, metrics, and a lightweight admin console.

## Why This Project Exists

Teams often end up with LLM calls scattered across services, scripts, and personal API keys. Revue Hub puts those calls behind one gateway so teams can manage access, routing, fallback, usage, and observability in one place.

It is also meant to demonstrate practical backend engineering with Rust:

- async HTTP services with `tokio` and `axum`
- OpenAI-compatible proxying for chat completions
- streaming and non-streaming responses
- virtual key authentication and model access control
- provider routing, fallback, and retry boundaries
- PostgreSQL-backed gateway state and request audit data
- optional Redis-backed cache and rate-limit paths
- Prometheus-style metrics and structured tracing logs
- a small admin console for day-to-day gateway operations

## v0.1.0 Scope

v0.1.0 focuses on the smallest useful internal AI gateway:

- `POST /v1/chat/completions`
- streaming and non-streaming response proxying
- virtual key authentication
- model-to-provider routing from PostgreSQL state
- fallback to another deployment when the primary provider fails
- per-virtual-key requests-per-minute rate limiting
- request logs with model, provider, status, latency, fallback flag, and token usage
- admin APIs and admin console for providers, models, deployments, virtual keys, requests, and metrics
- local mock OpenAI flow for end-to-end testing without a real OpenAI API key

## Out Of Scope For v0.1.0

- full multi-tenant organization hierarchy
- semantic cache
- prompt policy engine
- MCP gateway
- plugin marketplace
- every LLM provider adapter
- complex RBAC

These can be added after the core gateway path is stable.

## Architecture

Revue Hub uses a simple control-plane and data-plane split.

The data plane handles the hot request path: virtual key authentication, model access checks, rate limiting, routing, provider forwarding, streaming, fallback, metrics, and request logs.

The control plane handles admin-facing operations: managing providers, models, model deployments, virtual keys, model access, usage review, and metrics.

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

Open the admin console:

```text
http://127.0.0.1:3000/admin
```

The default configuration lives in [config/default.toml](config/default.toml). Environment values from [.env.example](.env.example) can override the TOML defaults.

### Admin Console Frontend

The embedded Admin Console source lives in [admin-web](admin-web). It uses Vite, React, TypeScript, `pnpm`, `react-router`, and `lucide-react`.

Install frontend dependencies:

```powershell
cd admin-web
pnpm install
```

Run the local Vite dev server:

```powershell
pnpm dev
```

By default, the Vite dev server proxies `/admin/api/*` to `http://127.0.0.1:3000`. Set `VITE_REVUE_HUB_GATEWAY_URL` before `pnpm dev` to point it at a different gateway.

Run frontend checks:

```powershell
pnpm lint
pnpm test -- --run
pnpm build
```

For production, build the frontend first. The Rust/Axum gateway serves the built assets from `admin-web/dist/` under `/admin`, and non-API `/admin/*` paths return the React shell for client-side routing. If `admin-web/dist/index.html` is missing, `/admin` returns `503 Service Unavailable` while the rest of the gateway can continue serving API traffic.

## Mock OpenAI E2E

Use the mock provider when you want to test the full gateway flow without a real OpenAI API key.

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

Open `http://127.0.0.1:3000/admin`, enter the admin token, create a virtual key for `gpt-4o-mini`, and call the gateway with the returned plaintext key:

```powershell
curl.exe http://127.0.0.1:3000/v1/chat/completions `
  -H "Authorization: Bearer rh_test_xxxxx" `
  -H "Content-Type: application/json" `
  -d '{\"model\":\"gpt-4o-mini\",\"messages\":[{\"role\":\"user\",\"content\":\"Say hello in one short sentence.\"}]}'
```

Expected response:

```json
{
    "id": "chatcmpl-mock",
    "object": "chat.completion",
    "model": "gpt-4o-mini"
}
```

## Testing

Run the default checks:

```powershell
.\scripts\check.ps1
```

Or run the underlying checks manually:

```powershell
cargo test --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo fmt --all -- --check
```

Run PostgreSQL and Redis backed tests:

```powershell
docker compose up -d

$env:REVUE_HUB_TEST_DATABASE_URL="postgres://revue_hub:revue_hub@localhost:5432/revue_hub"
$env:REVUE_HUB_TEST_REDIS_URL="redis://localhost:6379/0"

cargo test --locked -- --test-threads=1
```

For repeatable integration testing, use a clean temporary database instead of the local development database.
