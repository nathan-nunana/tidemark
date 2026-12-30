# List recipes
default:
    @just --list

# Run every check CI runs
check: rust-check web-check terraform-check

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

terraform-check:
    terraform fmt -check -recursive deploy/terraform
    cd deploy/terraform/cloudtrail/example && terraform init -backend=false -input=false > /dev/null && terraform validate

# Build the web UI, then a release server binary with the UI embedded
build:
    cd web && pnpm install --frozen-lockfile && pnpm build
    cargo build --release --locked -p tidemark-server

# Run the agent against a throwaway kind cluster (needs kind and docker)
kind-test:
    scripts/kind-test.sh

# Run the server on 127.0.0.1:7800
server:
    cargo run -p tidemark-server

# Run the web UI dev server, proxying API calls to the local server
web:
    cd web && pnpm dev
