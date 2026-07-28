# 05 — Proxy Non-Streaming Chat Completion

**What to build:** A calling application can send a non-streaming OpenAI-compatible chat completion request through Revue Hub using a Virtual Key and a logical Model name.

**Blocked by:** 04 — Manage Virtual Keys And Model Access.

**Status:** ready-for-agent

- [ ] `POST /v1/chat/completions` accepts non-streaming requests with a Bearer Virtual Key.
- [ ] The request path enforces Virtual Key authentication, Model Access, and Virtual Key requests-per-minute Rate Limit.
- [ ] Requests for unknown Models, forbidden Models, invalid keys, and rate-limited keys return stable OpenAI-compatible error envelopes.
- [ ] The gateway replaces the caller-facing Model with the selected Model Deployment's Upstream Model Name before forwarding.
- [ ] Non-routing request fields are forwarded unchanged to an OpenAI-compatible Provider.
