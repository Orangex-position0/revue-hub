# 10 — Expose Admin Logs And Metrics Dashboard

**What to build:** An admin can inspect recent gateway behavior from the Admin Console and metrics endpoint, including traffic, latency, errors, fallback, and token Usage.

**Blocked by:** 06 — Record Request Logs And Usage Asynchronously; 07 — Add Deterministic Fallback; 08 — Proxy Streaming Chat Completion.

**Status:** ready-for-agent

- [ ] The Admin Console can list recent Request Logs with status, latency, Model, Provider, fallback usage, and error summary.
- [ ] The Admin Console dashboard shows traffic, latency, error rate, and token Usage summaries.
- [ ] A Prometheus-style metrics endpoint exposes request count, latency, errors, fallback usage, and token Usage.
- [ ] Admin views do not expose Provider Secrets, Virtual Key plaintext, prompt content, or response content.
