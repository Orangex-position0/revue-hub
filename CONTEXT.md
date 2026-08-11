# Revue Hub

Revue Hub is an internal AI Gateway context for governing LLM access through shared gateway credentials, model routing, budgets, and request audit.

## Language

**Virtual Key**:
The gateway credential used by a caller to access LLM models. It uses an `rh_live_` or `rh_test_` prefix, is shown only once when created, and is stored as a hash plus display prefix.
_Avoid_: API key, token, credential

**Caller**:
An application or service that uses a virtual key to make inference requests through the gateway. A caller is not a user or an admin operator.
_Avoid_: client, consumer, user

**Key Mode**:
The `test` or `live` classification carried by a virtual key. It is not a full environment model.
_Avoid_: environment, stage

**Team**:
A shared ownership group for virtual keys, budgets, permissions, and audit aggregation. A team is useful when a key represents an application or multiple people.
_Avoid_: tenant, organization, account

**User**:
A person who owns or manages gateway access. A user can own virtual keys directly or participate in a team.
_Avoid_: member, operator, admin

**Admin Token**:
The shared management credential used to protect MVP admin APIs and the admin console. It is not a user account and does not create per-user audit.
_Avoid_: password, session, login

**Admin Session**:
A server-side browser management session created after a valid admin token sign-in. It is stored through an opaque `HttpOnly` cookie, backed by PostgreSQL, and proves that the browser has passed shared admin token verification, but it is not a user identity, operator account, or RBAC principal.
_Avoid_: user session, login session, account session

**Admin Console**:
The management surface for operating core gateway resources. In the MVP it can read and write models, model deployments, virtual keys, and request logs, but does not manage team membership or user accounts.
_Avoid_: dashboard, back office, control panel

**Seed Config**:
A bootstrap file used to create initial development or demo gateway resources. It is not the source of truth and does not continuously reconcile database state.
_Avoid_: runtime config, GitOps config

**Source of Truth**:
The authoritative state used by the running gateway. For MVP gateway resources, PostgreSQL is the source of truth.
_Avoid_: config file, cache

**Model**:
The internal logical model name exposed by the gateway to callers. A model hides provider names from caller contracts and can route to one or more model deployments.
_Avoid_: model group, public model name

**Model Alias**:
An alternate caller-facing name that maps to a gateway model. Model aliases are deferred beyond the MVP.
_Avoid_: model, deployment alias

**Model Deployment**:
A concrete provider-side model target behind a gateway model. It includes the provider, upstream model name, tokenizer selection, and routing metadata such as weight or fallback order.
_Avoid_: backend model, upstream model, provider model

**Provider**:
An upstream LLM service instance or OpenAI-compatible endpoint that hosts model deployments. Its kind determines adapter behavior; its name identifies the concrete upstream instance.
_Avoid_: vendor, supplier, backend

**Provider Kind**:
The adapter category for a provider. The MVP supports only `openai-compatible`.
_Avoid_: provider type, vendor type

**Provider Health**:
The observed availability state of a provider or model deployment. The MVP does not maintain provider health outside a single request.
_Avoid_: circuit state, uptime

**Provider Connectivity Test**:
A manually triggered admin diagnostic that checks whether a provider can be reached with its configured provider secret. It records the latest result but does not control routing.
_Avoid_: health check, circuit breaker, probe

**Provider Test Result**:
The latest recorded outcome of a provider connectivity test, including status, safe message, latency when an upstream request was attempted, and tested time.
_Avoid_: health state, test log, audit event

**Provider Secret**:
The upstream credential used to call a provider. In the MVP the gateway stores only the environment variable name that contains the secret, never the secret value itself.
_Avoid_: provider key, upstream key, API secret

**Fallback**:
The ordered retry path from one model deployment to the next when a provider call fails because the upstream is unavailable, rate-limited, or overloaded. MVP fallback is priority-based and deterministic.
_Avoid_: failover, backup route

**Streaming Fallback Boundary**:
The point after which a streaming response can no longer move to another model deployment. In the MVP fallback is allowed only before the first upstream chunk is sent to the caller.
_Avoid_: stream retry, stream failover

**Stream Outcome**:
The final request-level lifecycle result of a streaming caller request: completed, failed, or interrupted. A stream is completed only when its protocol terminal event reaches the caller, even when fallback involves multiple provider attempts.
_Avoid_: routing outcome, attempt outcome

**Stream Interruption Class**:
The terminal reason a stream did not complete, distinguishing upstream failure before the first chunk, upstream failure after the first chunk, and caller disconnect. A provider failure absorbed by successful fallback is a Route Attempt outcome, not a stream interruption.
_Avoid_: stream error, routing outcome

**Budget**:
The declared token allowance for a virtual key or team. A budget can block requests once recorded spend has reached the allowance; it is not a money budget.
_Avoid_: cost budget, spend budget, request quota

**Spend**:
The recorded token consumption attributed to a virtual key, team, model, and request. Spend is historical evidence based on recorded Usage, not a money calculation.
_Avoid_: billing, charge, cost

**Usage**:
The token counts the gateway records for a request. Usage can come from provider reporting, gateway estimation, or be unavailable when neither source can provide complete prompt, completion, and total token counts.
_Avoid_: metering

**Usage Provenance**:
The recorded source of a request's Usage: `reported`, `estimated`, or `unavailable`. Reported and estimated Usage each require complete prompt, completion, and total token counts; unavailable means the request kept its caller-visible outcome, but the gateway had neither complete provider-reported usage nor a successful estimator.
_Avoid_: usage type, usage status, metering source

**Usage Unavailable Reason**:
A safe, bounded diagnostic code explaining why Usage Provenance is `unavailable`. It is operator-facing detail, not a raw tokenizer error, request excerpt, or response excerpt.
_Avoid_: usage error, tokenizer error message, estimation detail

**Rate Limit**:
The gateway-enforced short-window allowance for a virtual key. It can limit requests per minute or tokens per minute; team-level limits are deferred.
_Avoid_: throttle, quota

**Model Access**:
The allow-list of gateway models a virtual key may call. Model access is checked before routing and does not expose provider-specific permissions to callers.
_Avoid_: permission, entitlement, deny-list

**Request Log**:
The metadata-only audit record for one caller request as seen by the gateway. In the MVP it records the final result, the final model deployment, and whether fallback was used, but not prompt or response content.
_Avoid_: attempt log, trace, event

**Route Attempt Log**:
The detailed historical record of one actual upstream request started against a provider while serving one caller request, retaining the provider and model deployment identities as they were at attempt time. Selecting, filtering, or rejecting a model deployment before an upstream request starts does not create a route attempt log.
_Avoid_: request log, retry log

**Route Attempt Outcome**:
The factual result of a route attempt: succeeded with a usable provider result, rejected by the provider, failed without a usable result, or cancelled because the caller disconnected. It is independent of whether routing continued to another model deployment.
_Avoid_: routing outcome, retry decision, fallback result

**Route Attempt Error Class**:
A safe, bounded classification of why a route attempt was rejected, failed, or cancelled. The canonical classes are `provider_rejected`, `rate_limited`, `provider_unavailable`, `timeout`, `transport_error`, `invalid_response`, `stream_interrupted`, `caller_disconnected`, and `unknown`; the class excludes raw upstream error messages and is absent when the attempt succeeds.
_Avoid_: provider error message, exception, error detail

**Route Attempt Latency**:
The complete elapsed lifetime of a route attempt, from immediately before its upstream request starts until it succeeds, is rejected, fails, or is cancelled. For a streaming attempt it ends with normal stream completion, upstream interruption, or caller disconnect, not with the first chunk.
_Avoid_: time to first byte, time to first chunk, request latency

**Route Attempt Order**:
The contiguous, one-based sequence of actual upstream requests within one caller request. Candidate model deployments that never start an upstream request do not consume an order value.
_Avoid_: retry count, timestamp order, insertion order

**Route Attempt Completeness**:
Whether a Request Log contains the complete Route Attempt Log sequence for its caller request, including a complete empty sequence when routing ended before any upstream request. Request Logs created before route attempt recording are explicitly incomplete rather than being treated as requests with no attempts.
_Avoid_: attempt availability, empty attempts, backfill status

**Chat Completion**:
The only OpenAI-compatible inference operation supported by the MVP. It includes both streaming and non-streaming responses.
_Avoid_: response API, embeddings, image generation

**Passthrough Payload**:
The caller's chat completion JSON body after the gateway extracts required routing fields. In the MVP all non-routing fields are forwarded unchanged to the selected provider.
_Avoid_: normalized request, canonical schema

**Upstream Model Name**:
The provider-specific model name sent in the proxied request body. It replaces the caller-facing gateway model before forwarding.
_Avoid_: model, alias

**Tokenizer**:
The explicitly configured, allow-listed token counting mechanism used when the gateway estimates missing Usage for a model deployment.
_Avoid_: token counter, encoder

**Tokenizer Version**:
The recorded tokenizer identity and implementation version used when estimated Usage is written for a Request Log. It lets operators understand which estimator produced historical token counts without making deployment configuration depend on implementation versions.
_Avoid_: library version, estimation version

**Operational API**:
An admin-facing API that exposes safe gateway state and diagnostics to operators. Request Log operational APIs expose Usage Provenance, and request log detail also exposes Tokenizer Version for estimated Usage and Usage Unavailable Reason for unavailable Usage.
_Avoid_: public API, caller API
