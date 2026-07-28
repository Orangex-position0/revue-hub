# 08 — Proxy Streaming Chat Completion

**What to build:** A calling application can send `stream: true` chat completion requests through Revue Hub and receive streamed OpenAI-compatible chunks without provider stitching after output has begun.

**Blocked by:** 07 — Add Deterministic Fallback.

**Status:** ready-for-agent

- [ ] `stream: true` requests are proxied as streaming responses.
- [ ] Streaming fallback can switch Model Deployments only before the first upstream chunk reaches the caller.
- [ ] Once a chunk has reached the caller, later upstream interruption is not retried on another Model Deployment.
- [ ] Streaming success and interruption outcomes are reflected in metadata-only Request Logs.
