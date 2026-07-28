# 06 — Record Request Logs And Usage Asynchronously

**What to build:** After a chat completion response is decided, Revue Hub records metadata-only Request Logs and provider-reported Usage without making observability failures part of the client response.

**Blocked by:** 05 — Proxy Non-Streaming Chat Completion.

**Status:** ready-for-agent

- [ ] Successful requests create metadata-only Request Logs after the response-critical path.
- [ ] Failed requests create metadata-only Request Logs with status, latency, model, provider, and error summary.
- [ ] Provider-reported Usage is recorded when present and left empty when absent.
- [ ] Prompt and response content are not stored in Request Logs.
- [ ] Failures while recording logs or Usage are logged internally and do not change the client response.
