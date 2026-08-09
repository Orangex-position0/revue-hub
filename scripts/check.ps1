$ErrorActionPreference = "Stop"

cargo test --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo fmt --all -- --check

if (Test-Path -LiteralPath "admin-web/package.json") {
    if (-not (Get-Command pnpm -ErrorAction SilentlyContinue)) {
        throw "pnpm is required for admin-web checks."
    }

    if (-not (Test-Path -LiteralPath "admin-web/node_modules")) {
        throw "admin-web dependencies are missing. Run `cd admin-web; pnpm install` first."
    }

    Push-Location "admin-web"
    try {
        pnpm lint
        pnpm test -- --run
        pnpm build
    }
    finally {
        Pop-Location
    }
}
