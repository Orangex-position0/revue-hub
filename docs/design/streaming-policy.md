# Streaming Policy

| Metadata | Value |
| --- | --- |
| Status | Accepted |
| Policy Version | 1.0 |
| Target Release | v0.2.0 |
| Owner | Revue Hub team |
| Last Reviewed | 2026-08-11 |
| Related Issues | [#25](https://github.com/Orangex-position0/revue-hub/issues/25), [#24](https://github.com/Orangex-position0/revue-hub/issues/24) |
| Supersedes | None |

## Change History

| Version | Date | Author | Summary |
| --- | --- | --- | --- |
| 0.1 | 2026-08-11 | Revue Hub team | Initial streaming interruption policy. |
| 1.0 | 2026-08-11 | Revue Hub team | Accepted the decision-complete policy for #25. |

## Purpose

This document defines the streaming lifecycle policy for OpenAI-compatible Chat Completion requests. It specifies the Streaming Fallback Boundary, Caller-visible behavior, terminal Request Log state, safe operator diagnostics, and required verification.

## Invariants

- Fallback is allowed only before the first upstream chunk is sent to the Caller.
- Fallback never starts after any upstream chunk has been sent to the Caller.
- Fallback never starts after the Caller has disconnected, even if no upstream chunk was sent.
- A stream is complete only after the protocol terminal event `data: [DONE]` reaches the Caller.
- The Gateway never fabricates `[DONE]` or injects a non-standard SSE error event.
- Every accepted streaming request makes one best-effort attempt to write exactly one terminal Request Log.
- Request Log failure never changes the Caller response.

## State Model

`stream_outcome` records the request-level terminal result:

- `completed`: the Caller received `data: [DONE]`.
- `failed`: the request failed before any upstream chunk reached the Caller.
- `interrupted`: the stream did not complete after it was accepted for streaming or the Caller disconnected.

`stream_interruption_class` records the terminal interruption cause:

- `upstream_before_first_chunk`
- `upstream_after_first_chunk`
- `caller_disconnected`

The class is `null` for a completed request. A Provider failure absorbed by successful Fallback belongs to its Route Attempt Log and does not become the Request Log interruption class.

For non-streaming and historical records, both fields are `null`. Historical values are not backfilled with inferred completion state.

## Policy Matrix

| Scenario | Fallback | Caller observation | Stream outcome | Interruption class | Safe reason code |
| --- | --- | --- | --- | --- | --- |
| Upstream fails before the first chunk and another Model Deployment succeeds | Allowed | Receives only the successful fallback stream | `completed` | `null` | Attempt-level reason in Route Attempt Log |
| All upstream attempts fail before the first chunk | Allowed until exhausted | Receives a gateway `502` JSON error | `failed` | `upstream_before_first_chunk` | Stable gateway error code |
| Upstream returns `2xx` and reaches EOF without any chunk | Allowed | Receives fallback stream, or a `502` JSON error when exhausted | `completed` or `failed` | `null` or `upstream_before_first_chunk` | `upstream_empty_stream` |
| Upstream read fails after the first chunk | Forbidden | Keeps prior chunks and receives an abnormal body or transport termination without `[DONE]` | `interrupted` | `upstream_after_first_chunk` | `upstream_read_failed` |
| Upstream reaches EOF after content but before `[DONE]` | Forbidden | Keeps prior chunks and receives an abnormal body or transport termination without `[DONE]` | `interrupted` | `upstream_after_first_chunk` | `upstream_missing_done` |
| Caller disconnects before completion | Forbidden | Connection is already closed | `interrupted` | `caller_disconnected` | `null` |
| `[DONE]` reaches the Caller | Not applicable | Receives a normally completed SSE stream | `completed` | `null` | `null` |

Once `[DONE]` has been forwarded, later upstream transport behavior does not change the completed outcome.

## Caller Contract

Before the first chunk, the Gateway can still return a normal JSON error response or move to the next Model Deployment. After the first chunk, the HTTP status and previously delivered chunks cannot be replaced; an upstream interruption therefore appears as an abnormal response-body or transport termination without `[DONE]`.

The Caller never receives operator-only diagnostic details. It receives the existing stable gateway error envelope before streaming begins, or an interrupted body after streaming begins.

## Request Logs And Operator Diagnostics

Request Logs expose `stream_outcome` and `stream_interruption_class` separately from `routing_outcome`. New records no longer use `stream_interrupted` as a routing outcome; the legacy value remains readable for historical compatibility.

The Admin Request Log list shows a Stream Outcome badge and a concise interruption class when present. The detail view shows:

- Stream Outcome and Stream Interruption Class
- Provider and Model Deployment
- attempt count and routing outcome
- stable safe reason code
- observed Usage
- trace ID and timing metadata

Raw `reqwest` or I/O errors, upstream response content, Provider URLs, Provider Secrets, and reusable Virtual Keys are not persisted or returned by the Admin API. Raw transport diagnostics may be written only to controlled tracing.

Upstream interruptions set a stable `error_code` and count toward existing Gateway error totals. `caller_disconnected` does not set `error_code`, does not replace `routing_outcome`, and does not count toward Gateway error totals.

The Request Log API supports exact-match `stream_outcome` and `stream_interruption_class` filters. Invalid values return `400`. The initial implementation adds no dedicated index; query performance should be measured before adding a partial or composite index.

## Usage

Interrupted streams retain only Usage explicitly reported by the Provider before termination. Missing Usage remains `null`; #25 does not estimate it or add a separate completeness field. The Gateway stops consuming the upstream stream after Caller disconnect instead of continuing solely to collect Usage.

## Persistence

The migration adds nullable `text` columns with `CHECK` constraints for the stable values. PostgreSQL enum types are not used. Non-streaming and historical records remain `null`, and the migration performs no completion-state backfill.

## Stream Lifecycle

A request-scoped `StreamLogGuard` owns terminal log state and observed Usage. Explicit completion and failure paths terminalize the guard. Dropping the response body before terminalization is treated as a best-effort `caller_disconnected` inference. The guard consumes its pending log record when scheduling persistence so no path submits it twice.

The implementation does not add a background stream pump, channel, durable `in_progress` record, or task supervisor. Forced process termination can still prevent best-effort log persistence.

SSE parsing must recognize complete events across arbitrary network chunk boundaries. Raw byte chunks are not protocol frame boundaries.

## Verification

Fast `Router::oneshot` integration tests cover:

- normal completion after `[DONE]`
- pre-first-chunk failure with successful Fallback
- exhausted pre-first-chunk failures
- `2xx` empty stream behavior
- upstream read failure after the first chunk
- clean EOF after content but before `[DONE]`
- Caller disconnect before the first chunk without starting Fallback
- Caller disconnect after the first chunk with observed Usage retained
- non-streaming records retaining `null` stream fields
- Admin API serialization, validation, pagination, and interruption filters
- Admin Console list, detail, and filter behavior

Real TCP tests cover Caller disconnect both before and after the first chunk. They verify that the Gateway stops the upstream, never starts Fallback for a disconnected Caller, retains only observed Usage, and writes exactly one `caller_disconnected` Request Log. A separate real TCP test verifies that an upstream failure after the first chunk reaches the Caller as an abnormal termination rather than a normal EOF or fabricated `[DONE]`.

## Non-goals

- Route Attempt Log details owned by #24
- Usage estimation owned by #29
- new interruption metrics
- raw upstream error retention
- synthetic SSE error events
- durable logging queues or retry infrastructure
- full Tokio task supervision
