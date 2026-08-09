# Revue Hub Admin Web

This is the embedded React Admin Console for Revue Hub. The Rust gateway serves the production build from `admin-web/dist` under `/admin`.

## Development

```powershell
pnpm install
pnpm dev
```

The Vite dev server proxies `/admin/api/*` to `http://127.0.0.1:3000` by default. Set `VITE_REVUE_HUB_GATEWAY_URL` to use another gateway.

## Checks

```powershell
pnpm lint
pnpm test -- --run
pnpm build
```

The Admin Token is only submitted to `POST /admin/api/session`; the React app keeps the returned CSRF token in memory and relies on the HttpOnly Admin Session cookie for browser authentication.
