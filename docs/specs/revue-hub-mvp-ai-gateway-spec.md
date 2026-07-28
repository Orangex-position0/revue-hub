# Revue Hub v0.1.0 AI Gateway Spec

## Problem Statement

Internal teams need one controlled entry point for LLM calls instead of letting each application call providers directly. Without a gateway, provider secrets spread across services, model access is hard to govern, fallback behavior is inconsistent, request usage is not auditable, and teams cannot see which applications are consuming LLM capacity.

Revue Hub should become a Rust-based internal AI Gateway that follows the useful architecture ideas from LiteLLM, Kong, and Envoy while staying smaller than a full LiteLLM replacement. The MVP should prove the gateway data plane and the minimum admin workflows needed to operate it.

## Solution

Build the v0.1.0 OpenAI-compatible gateway for `POST /v1/chat/completions` backed by PostgreSQL. Callers authenticate with a Virtual Key, request an internal Model, and Revue Hub routes that request to one or more priority-ordered Model Deployments on OpenAI-compatible Providers.

The MVP will include non-streaming and streaming proxying, Virtual Key authentication, Model Access allow-lists, requests-per-minute Rate Limit enforcement per Virtual Key, deterministic priority Fallback, metadata-only Request Logs, provider-reported Usage capture, Prometheus-style metrics, and an Admin Console protected by a shared Admin Token.

PostgreSQL is the Source of Truth for gateway resources. Seed Config exists only to bootstrap local development and demos. Provider Secrets are referenced by environment variable name and are not stored as secret values. Virtual Keys are shown once at creation and stored as hash plus display prefix.

The backend architecture follows a request lifecycle gateway architecture: LiteLLM-style capability modules, Clean Architecture dependency direction, and DDD-style domain language without full DDD tactical patterns. The data plane and control plane run in one process for the MVP, but are separated in code by HTTP entry points and use case orchestration.

## User Stories

1. As an application developer, I want to call Revue Hub with an OpenAI-compatible chat completion request, so that I do not need provider-specific client code.
2. As an application developer, I want to keep using streaming chat completions, so that user-facing applications can show tokens as they arrive.
3. As an application developer, I want to send a logical Model name instead of a provider model name, so that my application does not change when the upstream Provider changes.
4. As an application developer, I want failed upstream calls to fallback to another Model Deployment, so that transient provider outages do not always break my application.
5. As an application developer, I want clear `401`, `403`, `404`, and `429` responses from the gateway, so that caller-side errors are distinguishable from provider failures.
6. As an application developer, I want non-routing fields in my chat completion request to pass through unchanged, so that provider-specific options are not blocked by the gateway.
7. As an application developer, I want streaming fallback to stop after the first upstream chunk is sent, so that responses are not stitched together from different providers.
8. As a platform engineer, I want every application to use a Virtual Key, so that usage and access can be attributed to a calling client.
9. As a platform engineer, I want Virtual Keys to use `rh_live_` or `rh_test_` prefixes, so that keys are recognizable in logs and demos.
10. As a platform engineer, I want Virtual Keys to be shown only once and stored as hashes, so that leaked database rows do not expose reusable credentials.
11. As a platform engineer, I want each Virtual Key to have a Model Access allow-list, so that applications can only call approved Models.
12. As a platform engineer, I want each Virtual Key to enforce requests-per-minute Rate Limits, so that one application cannot overwhelm the gateway.
13. As a platform engineer, I want token-per-minute limits deferred, so that the MVP does not depend on unreliable local token estimation.
14. As a platform engineer, I want Budget and Spend to be visible but non-blocking in the MVP, so that budget enforcement can be added after Usage capture is trustworthy.
15. As a platform engineer, I want Request Logs to store metadata only, so that prompt and response contents are not retained by default.
16. As a platform engineer, I want Request Logs to capture final provider, final Model Deployment, status, latency, fallback usage, and provider-reported Usage, so that gateway behavior can be audited.
17. As a platform engineer, I want missing provider Usage to remain empty, so that Revue Hub does not present guessed token counts as facts.
18. As a platform engineer, I want upstream Provider Secrets referenced by environment variable name, so that real provider keys are not stored in PostgreSQL.
19. As a platform engineer, I want PostgreSQL to be the Source of Truth, so that admin changes and request logs use one authoritative state store.
20. As a platform engineer, I want Docker Compose for local PostgreSQL, so that the project is practical to run locally while remaining production-shaped.
21. As a platform engineer, I want Seed Config to create demo Providers, Models, Model Deployments, and Virtual Keys, so that a local demo can be bootstrapped quickly.
22. As a platform engineer, I want Seed Config to avoid continuous reconciliation, so that it does not overwrite Admin Console changes.
23. As an admin operator, I want an Admin Console protected by an Admin Token, so that I can operate the gateway without building a full login system in the MVP.
24. As an admin operator, I want to create and edit Providers, so that upstream service instances can be managed without changing code.
25. As an admin operator, I want Provider Kind to support `openai-compatible`, so that OpenAI, OpenAI-compatible routers, vLLM, Ollama-compatible APIs, and similar endpoints can be used through one adapter.
26. As an admin operator, I want to create and edit Models, so that internal logical names can be exposed to callers.
27. As an admin operator, I want to create and edit Model Deployments, so that each Model can route to concrete upstream model targets.
28. As an admin operator, I want Model Deployments to have priority order, so that Fallback behavior is deterministic and explainable.
29. As an admin operator, I want to create Virtual Keys for applications, so that each calling client has isolated access and audit attribution.
30. As an admin operator, I want to revoke or regenerate Virtual Keys, so that compromised or retired application credentials can be removed.
31. As an admin operator, I want to see recent Request Logs, so that I can diagnose failing Models, Providers, and calling clients.
32. As an admin operator, I want dashboard metrics for traffic, latency, error rate, and token Usage, so that I can understand gateway health.
33. As a reviewer, I want the MVP to defer Team membership and User account management, so that the project focuses on AI Gateway behavior rather than generic auth.
34. As a reviewer, I want the MVP to defer Model Alias support, so that Model Access and Request Logs remain direct and easy to verify.
35. As a reviewer, I want the MVP to defer Route Attempt Logs, so that request logging remains minimal until fallback diagnosis needs more detail.
36. As a reviewer, I want native Anthropic and Gemini adapters deferred, so that the first adapter can be implemented well.
37. As a reviewer, I want cost calculation deferred, so that Revue Hub does not claim inaccurate money-based Spend.
38. As a reviewer, I want prompt capture deferred and opt-in later, so that privacy is the default.
39. As a platform engineer, I want the backend organized around the request lifecycle, so that the hot path is easy to trace from HTTP entry to Provider response.
40. As a platform engineer, I want use case orchestration for chat completion, so that HTTP handlers do not directly coordinate auth, routing, providers, storage, and telemetry.
41. As a platform engineer, I want data-plane rules separated from control-plane CRUD, so that the hot path stays focused and testable.
42. As a platform engineer, I want a typed configuration module, so that environment variables and TOML configuration are loaded once and other modules do not read process environment directly.
43. As a platform engineer, I want Docker Compose to provide PostgreSQL and Redis, so that local development can exercise the production-shaped dependencies.
44. As a platform engineer, I want Key Cache Mode to support `off`, `local`, and `redis`, so that deployments can choose between strict freshness, single-node speed, and Redis-backed cache sharing.
45. As a platform engineer, I want `redis` Key Cache Mode to include local in-memory cache plus Redis plus PostgreSQL, so that the common fast path avoids unnecessary network calls.
46. As a platform engineer, I want Rate Limit Mode to support `local` and `redis`, so that single-node demos and shared multi-node counters are both possible.
47. As a platform engineer, I want Rate Limit enforcement to be impossible to disable in the MVP, so that Virtual Key RPM remains a real governance feature.
48. As an admin operator, I want every Admin API route to require Admin Token, input validation, and coarse rate limiting, so that the Admin Console does not become an unguarded state mutation surface.
49. As an admin operator, I want Admin Token to be read from environment-derived configuration, so that it is not stored in PostgreSQL or committed configuration.
50. As an admin operator, I want Admin API writes to go through admin use cases, so that one-time Virtual Key display, Provider Secret handling, and validation rules stay consistent.
51. As an application developer, I want OpenAI-compatible errors to have a consistent error envelope, so that gateway failures can be handled predictably by clients.
52. As a platform engineer, I want Request Logs, Usage updates, and metrics enrichment to run asynchronously after the response-critical path, so that observability failures do not break successful completions.
53. As a platform engineer, I want asynchronous recording failures to be best-effort in the MVP, so that the first version avoids queue and retry infrastructure.
54. As a reviewer, I want full Clean Architecture templates and full DDD tactical patterns deferred, so that the codebase does not accumulate architecture-only boilerplate.

## Implementation Decisions

- Revue Hub is an internal team AI Gateway, not a desktop gateway clone and not a full LiteLLM replacement.
- The data plane handles Virtual Key authentication, Model Access, Rate Limit checks, routing, proxying, streaming, Fallback, Request Logs, logs, and metrics.
- The control plane handles Admin Console workflows and management APIs for Providers, Models, Model Deployments, Virtual Keys, and Request Logs.
- The MVP uses one backend process for both data plane and control plane.
- Data-plane and control-plane code are logically separated through HTTP entry points and use case orchestration.
- The backend uses request lifecycle gateway architecture: capability modules inspired by LiteLLM, Clean Architecture dependency direction, and DDD-style language from the project glossary.
- The MVP does not use full DDD tactical patterns such as aggregate roots, domain events, factories, specification patterns, or repository traits for every table.
- The MVP does not use a full Clean Architecture directory template; use cases are the orchestration seam, not a reason to create pass-through layers.
- Use case orchestration coordinates the chat completion lifecycle and admin operations.
- HTTP modules parse protocol-specific requests, extract headers, call use cases, and map responses; they do not own routing, auth, provider, storage, or telemetry decisions.
- Use cases should not depend on `axum` request or response types.
- The chat completion use case consumes internal command data and returns an internal result that the HTTP layer maps to non-streaming or streaming responses.
- The admin use cases protect state changes behind shared Admin Token checks, input validation, and coarse rate limiting.
- Auth owns Admin Token checks, Virtual Key authentication, Key Cache, Model Access, and Rate Limit decisions.
- Key Cache Mode supports `off`, `local`, and `redis`; `redis` means local in-memory cache plus Redis plus PostgreSQL.
- Key revocation and Model Access updates may take up to the local cache TTL to take effect when Key Cache Mode is `local` or `redis`.
- Rate Limit Mode supports `local` and `redis`; there is no `off` mode for Rate Limit in the MVP.
- Local Rate Limit Mode is single-instance only and is not accurate across multiple gateway replicas.
- Redis Rate Limit Mode is the shared-counter path for multi-instance deployments.
- Docker Compose provides PostgreSQL and Redis for local development.
- Application defaults may use local cache and local rate limiting so Redis availability is not required for the simplest local run.
- A config module loads TOML and environment-derived settings into typed application configuration.
- Other modules do not read environment variables or configuration files directly.
- The config module owns server address, database URL, Redis URL, Admin Token source, Key Cache Mode, Rate Limit Mode, TTL settings, and Seed Config path.
- Storage uses PostgreSQL directly for the MVP and does not expose one large generic Store trait.
- Storage seams may be introduced later per use case when tests or multiple implementations justify them.
- Provider access uses a small chat-completion provider seam because fake upstream behavior is required to test fallback and streaming.
- The providers module owns the OpenAI-compatible anti-corruption layer and keeps provider-specific field handling out of routing.
- Routing owns Model Deployment resolution, priority ordering, fallbackable error classification, and Streaming Fallback Boundary decisions.
- Response-critical work stays synchronous: request parsing, Virtual Key authentication, Model Access, Rate Limit, deployment resolution, Provider calls, streaming, and Fallback decisions.
- Request Logs, Usage updates, metrics enrichment, and tracing/export callbacks run as best-effort asynchronous post-response work.
- Asynchronous recording failures are logged internally and do not change the already-decided client response in the MVP.
- Durable outbox, retry, and dead-letter behavior for asynchronous recording are deferred.
- All use cases return a unified internal error model that HTTP modules map to status codes and response bodies.
- OpenAI-compatible caller errors should use a stable error envelope with message, type, and code.
- PostgreSQL is the MVP Source of Truth for gateway resources and audit data.
- Docker Compose is the local development path for PostgreSQL and Redis.
- Seed Config bootstraps demo resources only and does not continuously reconcile with PostgreSQL.
- The MVP supports only `POST /v1/chat/completions`.
- The MVP supports both streaming and non-streaming chat completions.
- The MVP parses only the `model` and `stream` fields from the chat completion payload.
- The rest of the chat completion payload is treated as Passthrough Payload and forwarded unchanged.
- Before forwarding upstream, Revue Hub replaces the caller-facing Model with the selected Model Deployment's Upstream Model Name.
- Provider Kind supports only `openai-compatible` in the MVP.
- Provider represents a concrete upstream service instance, not only a vendor category.
- Provider Secrets are stored as environment variable names, not secret values.
- Virtual Key is the first governance handle for access, budget visibility, spend attribution, expiry, and audit.
- Virtual Key represents an application or calling client, not primarily a human user.
- Virtual Key format uses `rh_live_` and `rh_test_` prefixes.
- Virtual Key plaintext is shown only once. PostgreSQL stores hash and display prefix.
- Key Mode is `test` or `live`; there is no dedicated Environment resource in the MVP.
- Model is the internal logical name exposed to callers.
- Model Deployment is the provider-side target behind a Model.
- Model Access is an allow-list of Models on a Virtual Key.
- Requests for models outside a Virtual Key's Model Access return `403` and do not trigger Fallback.
- Routing uses deterministic priority order across Model Deployments.
- Fallback is triggered only for provider network errors, timeouts, `5xx`, and `429`.
- Caller errors such as invalid request, unauthorized key, forbidden Model Access, or missing Model do not trigger Fallback.
- Streaming Fallback is allowed only before the first upstream chunk reaches the caller.
- Once a streaming response has emitted a chunk to the caller, a later provider interruption is recorded as a failure and is not retried on another Model Deployment.
- Request Log records metadata only and does not store prompt or response content.
- Request Log records final result and final selected Model Deployment, not every Fallback attempt.
- Route Attempt Log is deferred beyond the MVP.
- Usage records provider-reported token counts only.
- Missing Usage is left empty rather than estimated.
- Budget is visible but non-blocking in the MVP.
- Spend is token consumption only in the MVP, not money-based cost.
- Rate Limit is a hard requests-per-minute limit on Virtual Key.
- Token-per-minute and Team-level Rate Limits are deferred.
- Admin Console and admin APIs are protected by one Admin Token in the MVP.
- User login, sessions, OAuth, password management, complex RBAC, and Team membership management are out of scope for the MVP.
- Admin Console is read/write for Providers, Models, Model Deployments, Virtual Keys, and Request Logs.
- Prometheus-style metrics and structured tracing are part of the MVP observability surface.

## Testing Decisions

- Tests should target gateway behavior at the highest useful seam: HTTP requests into the Revue Hub server with fake upstream Providers.
- Tests should verify externally visible behavior rather than internal function calls.
- The main integration seam is the OpenAI-compatible chat completion endpoint, because it exercises authentication, Model Access, routing, proxying, Fallback, Request Log creation, and Usage capture.
- The admin seam is the management API protected by Admin Token, because the Admin Console can be tested through the same contract later.
- Pure or near-pure rule tests should cover fallbackable error classification, Model Access decisions, key mode parsing, and Streaming Fallback Boundary behavior.
- Use case tests should avoid `axum` types and should verify orchestration behavior through internal commands and results when the HTTP integration seam is too broad for a specific branch.
- Provider tests should use a fake OpenAI-compatible upstream rather than mocking internal provider functions.
- Key Cache tests should cover all three modes: `off`, `local`, and `redis`.
- Rate Limit tests should cover local mode and Redis mode, with Redis mode proving shared counters across independent limiter instances.
- Admin API tests should cover missing Admin Token, invalid Admin Token, invalid input, coarse rate limiting, and successful state mutation.
- Error mapping tests should verify stable status codes and error envelopes for caller errors, provider errors, and internal errors.
- Async recording tests should verify that recording failures are logged or surfaced internally without changing the client response.
- Database behavior should be tested against PostgreSQL, not SQLite, because PostgreSQL is the Source of Truth and the project intentionally chose PostgreSQL-only for the MVP.
- Provider calls should use a local fake OpenAI-compatible upstream so tests can force success, timeout, `429`, `5xx`, invalid payload, streaming chunks, and mid-stream interruption.
- Non-streaming tests should cover successful proxying, upstream model replacement, Fallback on provider `5xx`, no Fallback on caller `403`, and provider-reported Usage capture.
- Streaming tests should cover successful SSE proxying, pre-first-chunk Fallback, and no Fallback after a chunk has reached the caller.
- Virtual Key tests should cover hash-based authentication, one-time plaintext creation behavior, key prefix display, Model Access allow-list rejection, and requests-per-minute Rate Limit rejection.
- Request Log tests should assert that metadata is stored and prompt/response content is not stored.
- Seed Config tests should assert bootstrap creation and should assert that repeated seed does not overwrite modified runtime state.
- Metrics tests should verify that request count, latency, error status, and fallback usage are observable without depending on exact histogram bucket implementation.
- Existing prior art is minimal: the current codebase only has a health check test, so new tests should establish the first integration testing pattern.

## Out of Scope

- LiteLLM feature parity.
- Desktop application shell.
- Native Anthropic, Gemini, or other non-OpenAI-compatible adapters.
- Additional OpenAI-compatible endpoints such as responses, embeddings, images, audio, or models.
- Model Alias support.
- Route Attempt Logs.
- Provider Health state, health-check driven routing, cooldown, and circuit breaker behavior.
- Hard Budget enforcement.
- Token-per-minute and Team-level Rate Limits.
- Money-based cost calculation and pricing tables.
- Local tokenizer estimation.
- Prompt and response content capture by default.
- Prompt audit and policy hooks.
- Semantic cache.
- MCP gateway support.
- Config import/export and GitOps-style reconciliation.
- SQLite support, except as a possible future demo mode.
- User login, sessions, OAuth, password management, complex RBAC, Team membership management, and organization hierarchy.
- Plugin marketplace.
- Separate data-plane and control-plane services.
- High-availability control plane managing multiple worker gateways.
- Redis pub/sub or versioned invalidation for immediate Key Cache updates.
- Durable async recording with outbox, retry, and dead-letter handling.
- Full Clean Architecture templates with pass-through use case layers.
- Full DDD tactical modeling with aggregate roots, domain events, factories, and repository traits for every table.

## Further Notes

This spec reflects the grill session decisions and should be treated as the v0.1.0 boundary for Revue Hub. The strongest demo path is: bootstrap local PostgreSQL with seed data, create or inspect a Virtual Key, call `POST /v1/chat/completions` with a logical Model, observe routing to an OpenAI-compatible Provider, trigger priority Fallback, and inspect metadata-only Request Logs and metrics.

The first implementation plan should start with typed configuration, Docker Compose for PostgreSQL and Redis, migrations, cache/rate-limit configuration, and the management/resource model before expanding the chat completion proxy path.
