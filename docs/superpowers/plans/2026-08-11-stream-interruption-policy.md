# Stream Interruption Policy Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Implement issue #25 so every accepted streaming request receives one terminal Request Log with an explicit stream outcome and interruption class, while preserving fallback, caller, Admin API, and UI contracts from Streaming Policy 1.0.

**Architecture:** Keep streaming request lifecycle state in a request-scoped `StreamLogGuard` owned by the response body stream. The guard performs explicit terminal writes for completed/upstream-failed paths and infers `caller_disconnected` from body drop; persistence remains best effort and exact-once through `Option::take`. Extend the existing Request Log schema/API/UI rather than adding a second reporting path.

**Tech Stack:** Rust 2024, Axum 0.8, Tokio, reqwest streaming, sqlx/PostgreSQL, React 19, TypeScript, Vitest.

## Global Constraints

- The accepted contract is `docs/design/streaming-policy.md`, Policy Version 1.0.
- Test seams are `Router::oneshot` plus controlled upstream for HTTP behavior, and real TCP for disconnect/abnormal transport behavior.
- Do not fabricate `[DONE]` or a nonstandard SSE error event.
- Do not persist raw upstream errors, response bodies, provider URLs, or secrets.
- Do not add a background pump, `mpsc` worker, `TaskTracker`, or a new metric.
- Historical and non-streaming rows keep both new columns `NULL`; do not backfill historical completion.

---

### Task 1: Persist and expose terminal stream state

**Files:**
- Create: `migrations/202608110002_stream_interruption_policy.sql`
- Modify/Test: `src/admin.rs`

**Interfaces:**
- Produces nullable `request_logs.stream_outcome` and `request_logs.stream_interruption_class` text columns with bounded `CHECK` constraints.
- Produces exact-match Admin API filters with the same names and HTTP 400 for unsupported values.

- [ ] **Step 1: Write failing Postgres-backed Admin API tests**

Add rows for `completed/NULL`, `interrupted/upstream_after_first_chunk`, and `interrupted/caller_disconnected`; assert exact filters return only their matching row and invalid values return 400.

```rust
let page = get_json(app.clone(), "/admin/api/request-logs?stream_outcome=interrupted&stream_interruption_class=caller_disconnected").await;
assert_eq!(page["total"], 1);
assert_eq!(page["data"][0]["stream_outcome"], "interrupted");
assert_eq!(page["data"][0]["stream_interruption_class"], "caller_disconnected");
```

- [ ] **Step 2: Run focused tests and verify RED**

Run: `cargo test request_logs_support_admin_filters request_logs_reject_invalid_query_parameters`
Expected: compile or assertion failure because the fields and filters do not exist.

- [ ] **Step 3: Add the schema and API fields**

Use nullable `TEXT` columns and constraints equivalent to:

```sql
alter table request_logs
  add column stream_outcome text,
  add column stream_interruption_class text,
  add constraint request_logs_stream_outcome_check
    check (stream_outcome is null or stream_outcome in ('completed', 'failed', 'interrupted')),
  add constraint request_logs_stream_interruption_class_check
    check (stream_interruption_class is null or stream_interruption_class in ('upstream_before_first_chunk', 'upstream_after_first_chunk', 'caller_disconnected'));
```

Extend `RequestLog`, `RequestLogQuery`, `RequestLogFilters`, both Request Log selects, `TryFrom`, and `append_request_log_filters`. Parse values with a bounded exact-match helper returning `AdminError::InvalidInput` for unknown values.

- [ ] **Step 4: Run focused tests and typecheck GREEN**

Run: `cargo test request_logs_`
Run: `cargo check`
Expected: PASS.

### Task 2: Make streaming completion and upstream interruption explicit

**Files:**
- Modify/Test: `src/proxy.rs`
- Modify as required by public result shape: `src/usecases/chat_completion.rs`

**Interfaces:**
- Produces `StreamOutcome::{Completed, Failed, Interrupted}` and `StreamInterruptionClass` mapped to stable DB strings.
- Produces request-scoped `StreamLogGuard` with exact-once finalization.
- Uses safe diagnostic codes `upstream_empty_stream`, `upstream_missing_done`, and `upstream_read_failed` only where the policy permits an error code.

- [ ] **Step 1: Write a failing completed-stream test**

Through the gateway router, consume `data: ...\n\ndata: [DONE]\n\n`, then assert one Request Log with `completed`, null class, retained provider-reported usage, and unchanged routing outcome.

- [ ] **Step 2: Run the focused completed-stream test and verify RED**

Run: `cargo test proxies_streaming_chat_completion -- --nocapture`
Expected: failure because `stream_outcome` is absent.

- [ ] **Step 3: Implement the minimal guard and `[DONE]` parser**

Track SSE event boundaries across arbitrary reqwest byte chunks, merge only observed provider Usage, and mark completed only after the full `data: [DONE]` event has been yielded. Keep terminal state in `Option<StreamLogRecord>` so every explicit terminal path calls `take()` once.

- [ ] **Step 4: Add one RED→GREEN slice for each upstream boundary**

Add and run focused tests for:

```text
HTTP 2xx + clean EOF before any chunk -> fallback; exhausted 502 + failed/upstream_before_first_chunk + upstream_empty_stream
content + clean EOF without [DONE] -> prior HTTP 200/chunks preserved + interrupted/upstream_after_first_chunk + upstream_missing_done
read error after first chunk -> prior HTTP 200/chunks preserved + interrupted/upstream_after_first_chunk + upstream_read_failed
[DONE] then later upstream error -> completed/NULL
```

Each test must also assert no fabricated `[DONE]`, no fallback after the first delivered chunk, and exactly one Request Log.

- [ ] **Step 5: Run streaming tests and typecheck**

Run: `cargo test stream -- --nocapture`
Run: `cargo check`
Expected: PASS.

### Task 3: Finalize caller disconnect without a detached background pump

**Files:**
- Modify/Test: `src/proxy.rs`

**Interfaces:**
- Body drop before a terminal state persists `interrupted/caller_disconnected`, actual HTTP status, null `error_code`, observed Usage only, and the existing routing outcome.
- Dropping the body also drops the reqwest upstream stream, stopping upstream consumption and preventing fallback.

- [ ] **Step 1: Write real-TCP tests for disconnect before and after first chunk**

Drive a real Axum listener with a raw TCP caller that closes its socket while upstream is pending, and another that closes after reading the first SSE chunk. Poll Request Logs and assert exactly one `caller_disconnected` record for each, null `error_code`, no fallback, and retained usage only if observed before disconnect.

- [ ] **Step 2: Run the two focused tests and verify RED**

Run: `cargo test caller_disconnect -- --nocapture`
Expected: failure because body drop currently skips terminal logging.

- [ ] **Step 3: Implement drop finalization**

Implement `Drop` on the stream guard so a non-terminal body drop takes the record, classifies it as `caller_disconnected`, and performs one bounded best-effort persistence attempt using the existing request-log mechanism. Do not continue polling upstream and do not overwrite `routing_outcome` or set `error_code`.

- [ ] **Step 4: Verify disconnect behavior and error metrics**

Run: `cargo test caller_disconnect -- --nocapture`
Run: `cargo test admin_api_exposes_logs_dashboard_and_metrics -- --nocapture`
Expected: PASS; disconnect rows are excluded from Gateway error count/rate because they retain a successful status and null `error_code`.

### Task 4: Add Admin UI diagnostics and filters

**Files:**
- Modify: `admin-web/src/features/admin/types.ts`
- Modify: `admin-web/src/pages/RequestLogsPage.tsx`
- Modify/Test: `admin-web/src/app/AdminApp.test.tsx`
- Modify/Test: `admin-web/src/features/admin/api.test.ts`

**Interfaces:**
- Request Log list shows an outcome badge and concise interruption class.
- Detail shows outcome/class alongside provider, model deployment, attempts/routing, Usage, and trace data already exposed by the API.
- Filter controls serialize exact `stream_outcome` and `stream_interruption_class` query parameters.

- [ ] **Step 1: Write failing UI and API serialization tests**

Assert an interrupted row renders warning tone/text, detail renders both new fields, and applying both filters requests:

```text
/admin/api/request-logs?stream_outcome=interrupted&stream_interruption_class=caller_disconnected&limit=25&offset=0
```

- [ ] **Step 2: Run focused Vitest files and verify RED**

Run: `npm test -- --run src/app/AdminApp.test.tsx src/features/admin/api.test.ts`
Expected: assertion failure because the UI/types do not expose the fields.

- [ ] **Step 3: Implement typed fields, filters, badge, and detail rows**

Use selects for bounded values (`Any`, canonical values) and warning tone for `interrupted`; do not render raw transport diagnostics.

- [ ] **Step 4: Run focused frontend verification GREEN**

Run: `npm test -- --run src/app/AdminApp.test.tsx src/features/admin/api.test.ts`
Run: `npm run build`
Expected: PASS.

### Task 5: Final verification and review

**Files:**
- Review all files changed for #25 against `docs/design/streaming-policy.md`.

- [ ] **Step 1: Format and lint**

Run: `cargo fmt --check`
Run: `cargo clippy --all-targets --all-features -- -D warnings`
Run from `admin-web`: `npm run lint`

- [ ] **Step 2: Run full suites**

Run: `cargo test --all-targets --all-features`
Run from `admin-web`: `npm test -- --run`

- [ ] **Step 3: Run two-axis code review**

Review Standards and Spec separately using the repository rules and issue #25 / `docs/design/streaming-policy.md`; fix every confirmed finding and rerun affected checks.

- [ ] **Step 4: Commit only #25 work**

Stage only #25 documentation, migration, source, and frontend hunks. Do not stage the pre-existing #24 ADRs, migration, implementation-order document, or unrelated hunks. Commit with `feat: define stream interruption policy (#25)`.
