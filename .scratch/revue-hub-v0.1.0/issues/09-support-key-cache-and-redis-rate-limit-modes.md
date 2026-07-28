# 09 — Support Key Cache And Redis Rate Limit Modes

**What to build:** Operators can choose strict database freshness, local single-node speed, or Redis-backed shared behavior for Virtual Key cache and requests-per-minute Rate Limit enforcement.

**Blocked by:** 05 — Proxy Non-Streaming Chat Completion.

**Status:** ready-for-agent

- [ ] `key_cache.mode = off` authenticates Virtual Keys through PostgreSQL without cache.
- [ ] `key_cache.mode = local` uses in-memory cache plus PostgreSQL and respects the configured local TTL.
- [ ] `key_cache.mode = redis` uses in-memory cache plus Redis plus PostgreSQL.
- [ ] `rate_limit.mode = local` enforces Virtual Key RPM in one gateway process.
- [ ] `rate_limit.mode = redis` enforces Virtual Key RPM through shared counters across independent limiter instances.
- [ ] Rate Limit has no `off` mode in v0.1.0.
