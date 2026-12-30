<p align="center"><img src="docs/assets/logo.svg" width="72" height="72" alt=""></p>

# Tidemark

Tidemark shows what changed outside your Kubernetes cluster and what it broke inside. It links AWS, GitLab and Terraform changes to their effect in Kubernetes, groups related events into one change, and replays an incident on a time slider. AI agents can ask the same questions through MCP.

Tidemark is in early development and nothing here is ready to run against a real cluster yet. The plan, scope and trade-offs are in the [design doc](docs/design.md).

"Tidemark" is a working name.

## Layout

| Path | What it is |
| --- | --- |
| `crates/tidemark-core` | The `ChangeEvent` model that every source is normalised into |
| `crates/tidemark-server` | The server binary, `tidemark`. It serves `/healthz` so far |
| `web` | React web UI. It will be embedded in the server binary |
| `docs` | Design doc and logo |

The per-cluster agent, the `tm` CLI and the collectors will get their own crates when work on them starts.

## Development

You need Rust 1.98 (`rust-toolchain.toml` installs it through rustup), Node 24, pnpm 10, [just](https://github.com/casey/just) and [cargo-deny](https://github.com/EmbarkStudios/cargo-deny).

```bash
just server   # API on 127.0.0.1:7800
just web      # UI on localhost:5173, proxying API calls to the server
just check    # everything CI runs
```

Set `TIDEMARK_LISTEN` or pass `--listen` to use another address. Set `RUST_LOG` to change the log level, for example `RUST_LOG=debug`. Logs are JSON.

## License

Apache License 2.0. See [LICENSE](LICENSE).
