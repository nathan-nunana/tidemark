# syntax=docker/dockerfile:1
# Two images from one build: `--target server` and `--target agent`.

FROM node:24-slim AS web
WORKDIR /src/web
RUN corepack enable
COPY web/package.json web/pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY web ./
RUN pnpm build

FROM rust:1.98.1-slim-bookworm AS build
WORKDIR /src
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY crates crates
COPY --from=web /src/web/dist web/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p tidemark-server -p tidemark-agent \
    && mkdir /out /data \
    && cp target/release/tidemark target/release/tidemark-agent /out/

FROM gcr.io/distroless/cc-debian12:nonroot AS server
COPY --from=build /out/tidemark /usr/local/bin/tidemark
# The default database, tidemark.db, is written here. Mount a volume to keep it.
COPY --from=build --chown=nonroot:nonroot /data /data
WORKDIR /data
EXPOSE 7800 7801
ENTRYPOINT ["/usr/local/bin/tidemark"]

FROM gcr.io/distroless/cc-debian12:nonroot AS agent
COPY --from=build /out/tidemark-agent /usr/local/bin/tidemark-agent
ENTRYPOINT ["/usr/local/bin/tidemark-agent"]
