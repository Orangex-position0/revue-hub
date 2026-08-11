# Route Attempt Logs Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Persist and expose a safe, ordered Route Attempt Log for every actual Provider request made while serving one caller request.

**Architecture:** Extend `LogRecord` into an asynchronously persisted log bundle containing the Request Log summary and all `RouteAttemptRecord` values. Persist the bundle in one PostgreSQL transaction, collect attempt facts in the existing non-streaming and streaming routing loops without changing fallback policy, and load attempts only through the existing Request Log detail endpoint.

**Tech Stack:** Rust 2024, Tokio, Axum, Reqwest, SQLx/PostgreSQL, React 19, TypeScript, Vitest, React Testing Library.

## Global Constraints

- Only an actual upstream HTTP request creates a Route Attempt Log; missing Provider Secret and other pre-routing failures do not.
- Logging is asynchronous, atomic per Request Log bundle, and best-effort; failure never changes the caller response.
- Store no prompt, response content, reusable Virtual Key, Provider Secret, base URL, or raw upstream error body.
- Preserve current fallback behavior and defer full post-first-chunk/caller-disconnect policy to #25.
- Existing Request Logs are marked `route_attempts_complete = false`; new bundles set it to `true`, including zero-attempt bundles.
- Do not stage or commit changes unless the user later requests it.

---

### Task 1: Route attempt schema and typed persistence bundle

**Files:**
- Create: `migrations/202608110001_route_attempt_logs.sql`
- Modify: `src/proxy.rs`

**Interfaces:**
- Produces: `RouteAttemptOutcome`, `RouteAttemptRecord`, `LogRecord.attempts`, and transactional `LogRecord::insert`.
- Migration produces: `request_logs.route_attempts_complete` and `route_attempt_logs` ordered by `(request_log_id, attempt_order)`.

- [ ] **Step 1: Write failing Rust unit tests**

Add tests that construct attempt records and assert the literal contracts: actual attempts receive contiguous one-based order, success has no error class, 429 maps to `rate_limited`, 5xx maps to `provider_unavailable`, timeout maps to `timeout`, transport failures map to `transport_error`, and `next_attempt_followed` records actual continuation.

- [ ] **Step 2: Run the focused tests and verify RED**

Run: `cargo test route_attempt -- --nocapture`

Expected: compilation/test failure because the route-attempt types and mappings do not exist.

- [ ] **Step 3: Add the forward-only migration**

Create a table with UUID primary key, non-null cascading `request_log_id`, positive `attempt_order`, safe Provider/Deployment snapshots, RFC3339-compatible `timestamptz` start, non-negative latency, bounded outcome/error checks, optional upstream status, and `next_attempt_followed`. Add `route_attempts_complete boolean not null default false` to `request_logs`; do not backfill attempts.

- [ ] **Step 4: Implement the minimal typed bundle**

Use Rust enums with exhaustive mappings for outcomes and error classes. Generate one Request Log UUID, begin a SQLx transaction, insert the Request Log with `route_attempts_complete = true`, insert all attempts with the same UUID in vector order, then commit. On any error, let transaction drop/roll back and return the SQLx error.

- [ ] **Step 5: Run focused and full Rust tests**

Run: `cargo test route_attempt -- --nocapture`

Run: `cargo test`

Expected: both pass.

### Task 2: Non-streaming attempt collection without routing changes

**Files:**
- Modify: `src/usecases/chat_completion.rs`
- Modify: `src/proxy.rs`

**Interfaces:**
- Consumes: `RouteAttemptRecord` and `LogRecord.attempts` from Task 1.
- Produces: complete attempt vectors for first success, rejection, fallback success, and final failure.

- [ ] **Step 1: Extend existing proxy integration tests first**

For the existing first-success, `falls_back_on_provider_5xx`, provider-4xx, and `returns_gateway_error_when_all_fallbacks_fail` scenarios, query the completed log bundle by trace and assert literal attempt order, outcomes, safe classes, status codes, and continuation flags. Add a missing-secret assertion proving zero attempts and `route_attempts_complete = true`.

- [ ] **Step 2: Run the focused tests and verify RED**

Run: `cargo test falls_back_on_provider_5xx -- --nocapture`

Expected with PostgreSQL integration enabled: failure because no attempt rows are persisted. Without the integration database, compilation plus Task 1 unit RED/GREEN remains the local gate and the integration test is retained for CI.

- [ ] **Step 3: Collect attempts around actual `forward` calls**

Capture `OffsetDateTime::now_utc()` and a fresh monotonic `Instant` immediately before each call. Discard the provisional record for `provider_api_key_missing`; otherwise append a `succeeded`, `rejected`, or `failed` record with the safe class and actual continuation fact. Pass the vector into the final `LogRecord` and derive Request Log `attempt_count` and `fallback_used` from it.

- [ ] **Step 4: Preserve error/fallback behavior**

Only distinguish Reqwest timeout from other transport errors for logging; retain the same fallbackable boolean and HTTP response behavior. Do not add retries, backoff, health filtering, cooldown, or circuit breaking.

- [ ] **Step 5: Run focused and full Rust tests**

Run: `cargo test proxy -- --nocapture`

Run: `cargo test`

Expected: pass.

### Task 3: Streaming attempt lifecycle and persistence failure observability

**Files:**
- Modify: `src/proxy.rs`
- Modify: `src/admin.rs`

**Interfaces:**
- Consumes: transactional log bundle from Task 1.
- Produces: full-lifecycle streaming attempt records and `revue_hub_log_persistence_failures_total`.

- [ ] **Step 1: Write failing streaming and failure-observability tests**

Extend existing streaming tests to assert a normal stream produces one successful attempt and a pre-first-chunk failure followed by fallback produces two ordered attempts. Add a pure counter test that calls the persistence-failure reporting function and observes an increment, naming the missing increment as the production break.

- [ ] **Step 2: Run focused tests and verify RED**

Run: `cargo test stream -- --nocapture`

Expected: failure because streaming attempts/counter are absent.

- [ ] **Step 3: Carry attempt state through `StreamLogRecord`**

Finalize the active attempt only when the stream completes or the existing upstream interruption branch runs. Preserve prior pre-first-chunk failed attempts. Keep #25-only caller-disconnect semantics out of this change while retaining the accepted enum value for later use.

- [ ] **Step 4: Emit safe persistence failure signals**

Centralize background bundle failures in one function that logs `trace_id` plus a safe message and increments an `AtomicU64`. Expose the counter through the existing Prometheus text endpoint with no dynamic labels.

- [ ] **Step 5: Verify streaming and metric behavior**

Run: `cargo test stream -- --nocapture`

Run: `cargo test admin_api_exposes_logs_dashboard_and_metrics -- --nocapture`

Run: `cargo test`

Expected: pass.

### Task 4: Admin Request Log detail API

**Files:**
- Modify: `src/admin.rs`

**Interfaces:**
- Produces: detail-only `route_attempts_complete: bool` and `route_attempts: Vec<RouteAttemptLog>` sorted by `attempt_order`.
- Preserves: list endpoint payload without embedded attempts.

- [ ] **Step 1: Write failing Admin API integration tests**

Insert one complete Request Log with attempts in reverse timestamp order and assert detail returns ascending `attempt_order`; assert list rows do not contain `route_attempts`. Insert a legacy Request Log and assert `route_attempts_complete = false` with an empty array.

- [ ] **Step 2: Run the focused test and verify RED**

Run: `cargo test admin_api_exposes_logs_dashboard_and_metrics -- --nocapture`

Expected with PostgreSQL integration enabled: failure because detail has no attempt fields.

- [ ] **Step 3: Implement the detail response**

Add serializable/SQLx row structs for safe attempt fields. Load the Request Log first, then fetch attempts by `request_log_id order by attempt_order asc`, returning a flattened Request Log detail object. Add `route_attempts_complete` to Request Log queries while keeping attempts out of list rows.

- [ ] **Step 4: Run Admin and full Rust tests**

Run: `cargo test admin -- --nocapture`

Run: `cargo test`

Expected: pass.

### Task 5: Admin Console attempt detail table

**Files:**
- Modify: `admin-web/src/features/admin/types.ts`
- Modify: `admin-web/src/app/AdminApp.test.tsx`
- Modify: `admin-web/src/pages/RequestLogsPage.tsx`
- Modify: `admin-web/src/styles.css`

**Interfaces:**
- Consumes: detail-only `route_attempts_complete` and `route_attempts` API fields.
- Produces: accessible ordered attempt table and distinct legacy/known-empty states.

- [ ] **Step 1: Write failing user-visible component tests**

Extend the Request Logs route fixture with two attempts returned out of timestamp order but in API order. Assert the detail complementary region contains a table named `Route attempts`, rows for attempt 1 and 2, visible text outcomes, safe error class, and `Yes/No` continuation. Add separate assertions for `Attempt details were not recorded.` and `No provider attempt was started.`.

- [ ] **Step 2: Run Vitest and verify RED**

Run from `admin-web`: `npm test -- --run src/app/AdminApp.test.tsx`

Expected: failure because the attempt table/states are absent.

- [ ] **Step 3: Add API types and minimal semantic table**

Define literal unions for outcome/error class and the complete `RouteAttemptLog` interface. Render a `<section>` with heading plus semantic `<table>` inside Request Log detail. Use stable attempt UUID keys, text-bearing `StatusBadge` elements, `—` for absent class/status, and no raw JSON or sensitive fields.

- [ ] **Step 4: Add responsive styling**

Reuse existing colors, borders, typography, and horizontal table scrolling. Do not create a new page, filters, animation, or design abstraction.

- [ ] **Step 5: Verify Admin Web**

Run: `npm test -- --run`

Run: `npm run lint`

Run: `npm run build`

Expected: all pass with no warnings.

### Task 6: Final migration and repository verification

**Files:**
- Verify all files above plus `CONTEXT.md` and ADR-006/ADR-007.

- [ ] **Step 1: Run formatting**

Run: `cargo fmt --check`

If it fails, run `cargo fmt`, then repeat `cargo fmt --check`.

- [ ] **Step 2: Run Rust quality gates**

Run: `cargo test`

Run: `cargo clippy --all-targets --all-features -- -D warnings`

- [ ] **Step 3: Run Admin Web quality gates**

Run from `admin-web`: `npm test -- --run`, `npm run lint`, and `npm run build`.

- [ ] **Step 4: Run repository drift check**

Run: `.\scripts\check.ps1`

- [ ] **Step 5: Review privacy and scope**

Confirm the migration, Rust structs, Admin API, UI fixtures, logs, and metrics contain none of the forbidden sensitive fields; confirm fallback branches and caller responses are unchanged; confirm user-owned `docs/design/` and `docs/v0.2.0-p1-implementation-order.md` remain untouched.
