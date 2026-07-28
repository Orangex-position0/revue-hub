# 07 — Add Deterministic Fallback

**What to build:** Non-streaming chat completion requests can move through priority-ordered Model Deployments when an upstream Provider failure is fallbackable.

**Blocked by:** 05 — Proxy Non-Streaming Chat Completion; 06 — Record Request Logs And Usage Asynchronously.

**Status:** ready-for-agent

- [ ] Provider network errors, timeouts, `5xx`, and `429` trigger fallback to the next priority Model Deployment.
- [ ] Caller errors such as invalid requests, invalid keys, forbidden Model Access, and missing Models do not trigger fallback.
- [ ] The final response comes from the first successful fallback target or returns a stable gateway error when all fallback targets fail.
- [ ] Request Logs record the final Provider, final Model Deployment, and whether fallback was used.
