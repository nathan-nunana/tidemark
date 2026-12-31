# List recipes
default:
    @just --list

# Run every check CI runs
check: rust-check web-check terraform-check helm-check docs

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

helm-check:
    helm lint deploy/helm/tidemark --set ingestToken.existingSecret=x
    helm lint deploy/helm/tidemark-agent --set cluster=c,serverUrl=http://x,ingestToken.existingSecret=x,hmacKey.existingSecret=x

# Build the user docs into target/book and check their links
docs:
    mdbook build docs
    scripts/docs-links.py target/book

# Rank the past incidents in crates/tidemark-server/ranking-cases and show the scores
ranking-cases:
    cargo test -p tidemark-server ranking::cases -- --nocapture

# Build the web UI, then a release server binary with the UI embedded
build:
    cd web && pnpm install --frozen-lockfile && pnpm build
    cargo build --release --locked -p tidemark-server

# Run the server tests on a throwaway Postgres in docker
test-postgres:
    scripts/postgres-test.sh

# Run the agent against a throwaway kind cluster (needs kind and docker)
kind-test:
    scripts/kind-test.sh

# Install the Helm charts with locally built images in a throwaway kind cluster
helm-test:
    scripts/helm-test.sh

# Run the server on 127.0.0.1:7800
server:
    cargo run -p tidemark-server

# Run the web UI dev server, proxying API calls to the local server
web:
    cd web && pnpm dev
