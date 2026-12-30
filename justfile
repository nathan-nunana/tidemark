# List recipes
default:
    @just --list

# Run every check CI runs
check: rust-check web-check

rust-check:
    cargo fmt --all --check
    cargo clippy --all-targets --locked -- -D warnings
    cargo test --locked
    cargo deny check

web-check:
    cd web && pnpm install --frozen-lockfile
    cd web && pnpm format:check
    cd web && pnpm lint
    cd web && pnpm typecheck
    cd web && pnpm test
    cd web && pnpm build

# Run the server on 127.0.0.1:7800
server:
    cargo run -p tidemark-server

# Run the web UI dev server, proxying API calls to the local server
web:
    cd web && pnpm dev
