# 04 — Manage Virtual Keys And Model Access

**What to build:** An admin can create and operate Virtual Keys for calling applications, with one-time plaintext display, hash storage, revocation, and Model Access allow-lists.

**Blocked by:** 03 — Manage Providers, Models, And Deployments.

**Status:** ready-for-agent

- [ ] Creating a Virtual Key returns plaintext once with an `rh_live_` or `rh_test_` prefix.
- [ ] PostgreSQL stores only the Virtual Key hash and display prefix.
- [ ] Admin APIs can list Virtual Keys without exposing reusable plaintext keys.
- [ ] Admin APIs can revoke or regenerate Virtual Keys.
- [ ] Admin APIs can configure Model Access allow-lists for a Virtual Key.
