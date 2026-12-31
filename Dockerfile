# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Two images from one build: `--target server` and `--target agent`.
# Base images are pinned by digest, so a retagged image can't change a build.
# To update one: docker buildx imagetools inspect <image:tag>

FROM node:24-slim@sha256:57701ab7c5e907b8a28c043c4ae5dad66156fc2016bc05602f07d688cf2c0202 AS web
WORKDIR /src/web
RUN corepack enable
COPY web/package.json web/pnpm-lock.yaml ./
RUN pnpm install --frozen-lockfile
COPY web ./
RUN pnpm build

FROM rust:1.98.1-slim-bookworm@sha256:ff521445a372125ed4f76e1453a1f8098f2d05332d1601d30db1c1f62757e730 AS build
WORKDIR /src
COPY rust-toolchain.toml Cargo.toml Cargo.lock ./
COPY crates crates
COPY --from=web /src/web/dist web/dist
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p tidemark-server -p tidemark-agent \
    && mkdir /out /data \
    && cp target/release/tidemark target/release/tidemark-agent /out/

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f AS server
COPY --from=build /out/tidemark /usr/local/bin/tidemark
# The default database, tidemark.db, is written here. Mount a volume to keep it.
COPY --from=build --chown=nonroot:nonroot /data /data
WORKDIR /data
EXPOSE 7800 7801
ENTRYPOINT ["/usr/local/bin/tidemark"]

FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f AS agent
COPY --from=build /out/tidemark-agent /usr/local/bin/tidemark-agent
ENTRYPOINT ["/usr/local/bin/tidemark-agent"]
