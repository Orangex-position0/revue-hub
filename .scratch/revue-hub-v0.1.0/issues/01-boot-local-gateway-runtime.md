# 01 — Boot Local Gateway Runtime

**What to build:** A developer can start Revue Hub locally with typed application configuration, PostgreSQL, Redis, and a health check that proves the gateway process is alive.

**Blocked by:** None — can start immediately.

**Status:** done

- [x] Docker Compose starts PostgreSQL and Redis for local development.
- [x] The gateway loads typed settings from TOML and environment-derived values.
- [x] The existing health check still works through the configured server address.
- [x] The project no longer advertises or depends on SQLite for v0.1.0 runtime state.
