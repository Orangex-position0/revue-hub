# 03 — Manage Providers, Models, And Deployments

**What to build:** An admin can manage the provider and model routing resources needed for one logical Model to resolve to priority-ordered OpenAI-compatible Model Deployments.

**Blocked by:** 02 — Create Admin Security Shell.

**Status:** done

- [x] Admin APIs can create, edit, list, and disable Providers.
- [x] Admin APIs can create, edit, list, and disable Models.
- [x] Admin APIs can create, edit, list, and disable Model Deployments.
- [x] Model Deployments store Provider, Upstream Model Name, and deterministic priority order.
- [x] Provider Secrets are stored as environment variable names, never as secret values.
