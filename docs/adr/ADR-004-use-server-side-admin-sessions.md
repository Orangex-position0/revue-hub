# Use Server-Side Admin Sessions

Revue Hub v0.2.0 keeps Admin Token as the shared management credential, but browser use should not require JavaScript to retain that token after sign-in. Admin Token is accepted only by `POST /admin/api/session`; a successful sign-in creates a 12-hour PostgreSQL-backed Admin Session, stores only an opaque session id in an `HttpOnly; SameSite=Strict; Path=/admin` cookie, and requires a session-bound CSRF header for state-changing Admin API calls.

`GET /admin` remains a public static shell so unauthenticated browsers can load the sign-in surface. The protected boundary is `/admin/api/*`, where reads require a valid Admin Session cookie and state-changing calls also require the session CSRF header.

Missing, unknown, expired, and revoked sessions all return the same `401 unauthorized` Admin API response. Expired sessions are rejected during authentication; P0 does not add a background session cleanup worker because session lifecycle management beyond sign-in, request authentication, and sign-out is not part of the issue.

We considered continuing Bearer Admin Token authentication for all Admin API routes, but that would preserve the exact browser-token exposure this change is meant to remove. We also considered in-memory sessions and full User accounts; in-memory sessions would conflict with PostgreSQL as the gateway source of truth, while User accounts, OAuth, password management, and RBAC remain outside the P0 hardening scope.
