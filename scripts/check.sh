#!/usr/bin/env bash
set -euo pipefail

cargo test --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo fmt --all -- --check

if [ -f "admin-web/package.json" ]; then
  if ! command -v pnpm >/dev/null 2>&1; then
    echo "pnpm is required for admin-web checks." >&2
    exit 1
  fi

  if [ ! -d "admin-web/node_modules" ]; then
    echo "admin-web dependencies are missing. Run 'cd admin-web && pnpm install' first." >&2
    exit 1
  fi

  (
    cd admin-web
    pnpm lint
    pnpm test -- --run
    pnpm build
  )
fi
