# Usage Estimation Policy

| Metadata | Value |
| --- | --- |
| Status | Draft |
| Policy Version | 0.1 |
| Target Release | v0.2.0 |
| Owner | Revue Hub team |
| Last Reviewed | 2026-08-11 |
| Related Issues | [#29](https://github.com/Orangex-position0/revue-hub/issues/29), [#19](https://github.com/Orangex-position0/revue-hub/issues/19) |
| Supersedes | None |

## Change History

| Version | Date | Author | Summary |
| --- | --- | --- | --- |
| 0.1 | 2026-08-11 | Revue Hub team | Initial tokenizer-based fallback Usage estimation policy. |

## Purpose

This document defines how Revue Hub records Usage when a Provider does not return complete token counts. It specifies Usage Provenance, tokenizer selection, governance effects, streaming and fallback behavior, safe diagnostics, retention boundaries, and required verification for tokenizer-based fallback estimation.

## Invariants

- Provider-reported Usage is used unchanged when it contains complete `prompt_tokens`, `completion_tokens`, and `total_tokens`.
- Estimated Usage is written only when provider-reported Usage is missing or incomplete and a configured estimator succeeds.
- Reported and estimated Usage each require complete prompt, completion, and total token counts.
- A Request Log never mixes reported and estimated token fields.
- Usage estimation never changes the Caller-visible response status or body.
- Request and response content may be held only in request-scoped memory while processing and must not be persisted, traced, logged, or returned in diagnostics.
- Interrupted streams without complete provider-reported Usage are not estimated.

## Provenance Model

`usage_provenance` records the source of the Request Log Usage:

- `reported`: the Provider returned complete prompt, completion, and total token counts.
- `estimated`: the Provider did not return complete Usage and the gateway estimated complete prompt, completion, and total token counts.
- `unavailable`: neither complete provider-reported Usage nor successful estimation was available.

When `usage_provenance` is `unavailable`, token fields remain `null`.

Request Log detail may expose a bounded `usage_unavailable_reason`, such as:

- `tokenizer_unavailable`
- `estimation_failed`
- `incomplete_stream`

The reason must not contain raw tokenizer errors, request content, response content, Provider URLs, Provider Secrets, or reusable Virtual Keys.

## Tokenizer Selection

Tokenizer selection belongs to the Model Deployment because estimation depends on the provider-side upstream model target, not the caller-facing Model.

Model Deployment configuration stores a stable `tokenizer_key`. The initial allow-list is:

- `o200k_base`
- `cl100k_base`

The gateway does not perform remote tokenizer discovery and does not infer tokenizer selection from Provider or model names. Missing or unknown tokenizer keys make estimation unavailable for that deployment.

When estimated Usage is written, Request Log detail records `tokenizer_version`, a historical identifier for the tokenizer key and implementation version used for that estimate. Deployment configuration does not include implementation versions.

## Governance

Estimated Usage contributes to historical Spend because Spend is based on recorded Usage.

Estimated Usage affects Virtual Key Budget and token-per-minute enforcement only after it is recorded. It does not block the current request during preflight checks because estimation happens after the Provider response has been processed.

## Streaming

Completed streams use complete provider-reported Usage when present. If the Provider does not report complete Usage and the stream completes normally, the gateway may estimate complete Usage from request-scoped input and output content.

Interrupted streams retain complete provider-reported Usage when present. If an interrupted stream does not include complete provider-reported Usage, the Request Log records `usage_provenance = unavailable` and `usage_unavailable_reason = incomplete_stream`.

The gateway does not continue consuming an upstream stream after Caller disconnect solely to collect or estimate Usage.

## Fallback

Usage estimation applies only to the final Caller-visible successful response. Failed Route Attempts are not estimated and do not contribute request-level Usage.

Route Attempt Logs remain diagnostics for provider attempts and do not carry Usage in this policy.

## Operational APIs

Request Log list and detail expose `usage_provenance`.

Request Log detail additionally exposes:

- `tokenizer_version` when Usage is estimated
- `usage_unavailable_reason` when Usage is unavailable

Dashboard and metrics continue to expose aggregate token totals without splitting by Usage Provenance. Daily provenance-aware aggregation is owned by #27.

## Accuracy Limits

Estimated Usage is an approximation produced by the configured tokenizer. It can differ from Provider-reported Usage because Providers may apply model-specific serialization, hidden system tokens, tool-call formatting, multimodal accounting, or implementation changes that are not visible to the gateway.

Operators should treat estimated Usage as governance-grade historical evidence, not Provider billing evidence. Money-based Cost reporting is owned by #30 and must preserve Usage Provenance.

## Verification

Tests should cover:

- complete provider-reported Usage is stored unchanged as `reported`
- incomplete provider-reported Usage falls back to estimation
- missing provider-reported Usage falls back to estimation
- unsupported or missing tokenizer records `unavailable`
- estimation failure records `unavailable` with a bounded reason
- estimated Usage contributes to subsequent Budget and token-per-minute checks
- estimated Usage does not block the current request preflight
- non-streaming successful responses can be estimated
- completed streaming responses can be estimated
- interrupted streams without complete provider-reported Usage are `unavailable`
- fallback estimates only the final Caller-visible successful response
- Request Log APIs expose provenance, tokenizer version, and unavailable reason at the agreed surfaces
- request and response content is not persisted or exposed through logs, traces, APIs, or metrics

## Non-goals

- Provider billing reconciliation
- Route Attempt Usage accounting
- automatic tokenizer discovery
- tokenizer inference from Provider or model names
- provenance-aware daily aggregates, owned by #27
- money-based Cost reporting, owned by #30
- estimating incomplete interrupted streams
