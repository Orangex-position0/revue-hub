# 02 — Create Admin Security Shell

**What to build:** An admin can access protected management surfaces only with the shared Admin Token, and unsafe admin requests are rejected before any state-changing work runs.

**Blocked by:** 01 — Boot Local Gateway Runtime.

**Status:** ready-for-agent

- [ ] Admin API requests without the Admin Token are rejected.
- [ ] Admin API requests with an invalid Admin Token are rejected.
- [ ] Admin API requests pass through shared input validation and coarse rate limiting before state changes.
- [ ] The Admin Console keeps the Admin Token in memory and does not persist it to local storage.
