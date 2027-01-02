<p align="center"><img src="docs/assets/logo.svg" width="72" height="72" alt=""></p>

# Tidemark

Tidemark shows what changed outside your Kubernetes cluster and what it broke inside. It links AWS, GitLab, GitHub, Terraform, Argo CD, Flux and Helm changes to their effect in Kubernetes, groups related events into one change, and lays each alert out on a timeline: what changed on one side, what it broke on the other. A service map replays the same moments on a time slider. AI agents can ask the same questions through MCP.

Tidemark is in early development. The plan, scope and trade-offs are in the [design doc](docs/design.md), and the docs, published at https://nathan-nunana.github.io/tidemark/ from [`docs/guide`](docs/guide/introduction.md), cover trying it, installing it and connecting each source. Start with the [Quickstart](docs/guide/quickstart.md).

"Tidemark" is a working name.

## What it looks like

These are from the demo, which you can run yourself in a minute with the [Quickstart](docs/guide/quickstart.md).

![Replay's timeline: an alert, its most likely cause with its diff, and the changes on the left lining up with each service's health on the right](docs/assets/screens/replay.png)

## How it works

Tidemark only reads. It never changes the systems it watches and never stores Secret values or tokens.

1. **Sources send changes in.** An agent in each cluster watches workloads, ConfigMaps, Services, HPAs, Nodes, Argo CD and Flux, and sends each spec change and each health change to the server. AWS CloudTrail, GitLab, GitHub and Terraform send webhooks or events. Each change records who made it when the source can say, and `unknown` when it can't.
2. **Related events become one change.** Events that share a commit, an image or a pipeline are grouped, so a merge, its CI pipeline and the rollout it caused show as one change instead of three.
3. **Alerts arrive from your alerting tools.** Alertmanager, Grafana and PagerDuty send alerts to Tidemark. For each alert it looks at the changes before it and scores them by simple rules you can read: did it change the service that alerted or something it depends on, was it in the same namespace, how close was it to the alert, was it made by a person rather than automation. The best few are the likely causes, each shown with its points and the reason for each.
4. **You read what happened.** Replay's timeline runs down the page like a log: the changes on the left, each service's health on the right, and the alert across the middle, so the change that came just before the trouble lines up with it. The map shows how the services depend on each other at any moment on a time slider.

### The screens

**Replay** opens on the timeline of the latest alert. Every minute is labelled with its time and how long before or after the alert it was, such as T−4m. The changes sit on the left, labelled when they were made outside CI, when nobody can tell who made them, or when they arrived late. Each service that went unhealthy gets a column on the right that says what happened in words, such as "Port 5432 closed", and what it depends on. Click a change or a stretch of health to see it in full, and **Copy as Markdown** to paste the whole story into a postmortem. [More on Replay](docs/guide/use/replay.md).

**Map** beside it shows the services that went wrong and their neighbours, and how they call each other, at any moment you choose. Press Play or drag the slider: services turn red while failing and orange while affected by something they depend on.

![Replay's map: the services near the trouble, the likely cause tagged, and a row of changes and alerts on a time slider below](docs/assets/screens/replay-map.png)

**Alerts** lists recent alerts. Pick one to see its most likely cause and score, how the failure spread from service to service, and a place to record what actually caused it, so the next person starts from that. [More on Alerts](docs/guide/use/alerts.md) and [how causes are ranked](docs/guide/use/causes.md).

![Alerts: an alert with its most likely cause, its score and how it spread](docs/assets/screens/alerts.png)

**Changes** lists every change, newest first, across clusters and sources, with who made it and what changed, labelled when it was made outside CI, when nobody can tell who made it, or when it arrived late. It warns when an agent was offline, since changes from then may be missing or late. **Replay from here** opens Replay at that change. [More on Changes](docs/guide/use/changes.md).

![Changes: changes from AWS, Helm, Kubernetes, Terraform and GitLab, with one opened](docs/assets/screens/changes.png)

**Ask an agent** shows what people's AI agents asked Tidemark through `tm mcp`, what it read to answer, and what it sent back. Agents see only their person's teams' changes. [More on Ask an agent](docs/guide/use/ask-an-agent.md) and [connecting an agent](docs/guide/agents.md).

![Ask an agent: a question an agent asked and the ranked changes it got back](docs/assets/screens/agent.png)

**Sources** shows each source and cluster, whether it is receiving, whether it can say who made a change, and how long changes are kept. [More on Sources](docs/guide/use/sources.md).

![Sources: each source with its status and whether it can say who made a change](docs/assets/screens/sources.png)

### Getting help

- New to Tidemark: run the demo in the [Quickstart](docs/guide/quickstart.md), then [install it on EKS](docs/guide/install/eks.md) or [on another cluster](docs/guide/install/another-cluster.md).
- Something not working: see [Troubleshooting](docs/guide/troubleshooting.md).
- Found a bug or have a question: [open an issue](https://github.com/nathan-nunana/tidemark/issues).

## Layout

| Path | What it is |
| --- | --- |
| `crates/tidemark-core` | The `ChangeEvent` model that every source is normalised into, and credential redaction |
| `crates/tidemark-agent` | The per-cluster agent, `tidemark-agent`: watches Kubernetes and pushes changes to the server |
| `crates/tidemark-server` | The server binary, `tidemark`: SQLite or Postgres change store and the v1 API |
| `crates/tidemark-cli` | The `tm` binary: `tm changes` and `tm causes` from a terminal, and `tm mcp`, an MCP server that lets AI agents read changes and ranked causes |
| `web` | React web UI, embedded in the server binary by release builds |
| `deploy/helm` | Helm charts for the server (`tidemark`) and the agent (`tidemark-agent`) |
| `scripts` | The kind integration test and the Helm install test |
| `docs/guide` | The user docs, built with mdBook by `just docs` and published to GitHub Pages from `main` |
| `docs` | Design doc, roadmap, security review and logo |

The other collectors will get their own crates when work on them starts.

## Development

You need Rust 1.98 (`rust-toolchain.toml` installs it through rustup), Node 24, pnpm 10, [just](https://github.com/casey/just), [cargo-deny](https://github.com/EmbarkStudios/cargo-deny), [mdBook](https://rust-lang.github.io/mdBook/) 0.5 (`cargo install mdbook --locked`) and Python 3.

```bash
just server   # API and UI on 127.0.0.1:7800
just web      # UI with hot reload on localhost:5173, proxying API calls to the server
just check    # everything CI runs
just build    # release binary at target/release/tidemark, with the UI embedded
just kind-test  # the agent against a throwaway kind cluster; needs kind and docker
just test-postgres  # the server's tests against Postgres 17 in docker
just ranking-cases  # rank the past incidents in the test suite; see docs/ranking-cases.md
just docs     # build the user docs into target/book and check their links
```

To see Tidemark with data before any source is connected, start it with the built-in demo: a 30-minute checkout outage that ends when the server starts, and the two hours around it in a second cluster, with changes from every source, four alerts and what people's agents asked:

```bash
cargo run -p tidemark-server -- --demo
```

Then open http://127.0.0.1:7800. The demo uses an in-memory database, so it never touches `tidemark.db`. Debug builds serve the UI from `web/dist`, so run `pnpm build` in `web` first.

## The tm CLI

`tm` reads a running server; its options are in the [tm reference](docs/guide/reference/tm.md). Without a token it reaches a server without sign-in at `http://127.0.0.1:7800`. With sign-in on, set `TIDEMARK_TOKEN` to an agent token from the teams file and `TIDEMARK_URL` to the server it is for; `tm` refuses a token without a URL.

```bash
cargo run -p tidemark-cli -- changes --ns payments --since 2h
cargo run -p tidemark-cli -- causes CheckoutErrors
```

## Server settings

Every flag and environment variable is in the [server flags reference](docs/guide/reference/server.md), and `tidemark --help` prints them. The defaults run a server on `127.0.0.1:7800` with SQLite in `tidemark.db`. Set `RUST_LOG` to change the log level, for example `RUST_LOG=debug`. Logs are JSON.

## Sources screen

The Sources screen, and `GET /v1/sources`, list each Kubernetes cluster, each AWS account CloudTrail has sent changes from, GitLab and GitHub. Each row says whether its changes name who made them, when Tidemark last heard of one, and how long they are kept. A cluster names who only when its agent reads the audit log, and agents say so in their heartbeats. An agent that misses its heartbeats is shown as offline. An agent that can do more than read what it watches, such as write Deployments or read Secrets, lists those permissions, and the row shows them in orange. Signed-in users only see the rows their teams cover.

## Sign-in and teams

Without sign-in, anyone who can reach the server reads every change, so it only listens on loopback and answers reads only for requests addressed to `localhost`. To serve a team, register Tidemark with your OIDC provider and set the `--oidc-*` flags, `--public-url` and `--teams-file`, as the [server flags reference](docs/guide/reference/server.md#sign-in) lists. Each user then sees the changes their teams cover, and every read goes in the read audit log, which admins read at `GET /v1/audit`. `--demo` can't be combined with sign-in.

## Install with Helm

There are two images, `ghcr.io/nathan-nunana/tidemark` and `ghcr.io/nathan-nunana/tidemark-agent`, published for each `vX.Y.Z` tag, and a chart for each in `deploy/helm`. The server runs once; an agent runs in every cluster you watch. Both charts take tokens from Secrets you create, never from values.

```bash
kubectl create namespace tidemark
token=$(openssl rand -hex 32)
kubectl -n tidemark create secret generic tidemark-ingest --from-literal=token="$token"
kubectl -n tidemark create secret generic tidemark-hmac --from-literal=key=$(openssl rand -hex 32)
printf 'clusters:\n  - name: prod-eu-1\n    token_sha256: %s\n' "$(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)" > senders.yaml
helm install tidemark deploy/helm/tidemark -n tidemark --set-file senders=senders.yaml
helm install tidemark-agent deploy/helm/tidemark-agent -n tidemark \
  --set cluster=prod-eu-1,serverUrl=http://tidemark.tidemark.svc:7801 \
  --set ingestToken.existingSecret=tidemark-ingest,hmacKey.existingSecret=tidemark-hmac
```

Without sign-in, the UI only answers inside the server's pod: `kubectl -n tidemark port-forward statefulset/tidemark 7800` and open http://localhost:7800. Set `oidc.*` in the server chart to serve it to your team. [Install on EKS](docs/guide/install/eks.md) walks through a full install with the audit log and sign-in, and the pages beside it connect each source. `just helm-test` installs both charts in a kind cluster with images built from this checkout.

## Kubernetes agent

`tidemark-agent` watches one cluster's workloads, Services, ConfigMaps, HPAs, Nodes, Argo CD Applications and Flux Kustomizations, and sends their spec changes and workload health to the server. It only reads, never reads Secrets unless Helm values diffs are on, and hashes ConfigMap values before they leave the cluster. Its flags, and what its ClusterRole grants, are in the [agent flags reference](docs/guide/reference/agent.md).

The watch API doesn't say who made a change, so the actor is `unknown` unless the agent reads the cluster's audit log: from CloudWatch Logs on EKS with `--audit-log-group`, or as the API server's audit webhook elsewhere, which the agent chart's `auditWebhook` values set up. [Watch another cluster](docs/guide/install/another-cluster.md#a-cluster-that-isnt-on-eks) shows the policy, a certificate and the webhook config. The design doc explains how audit events are matched to changes.

## API

Every endpoint, with its parameters and answers, is in the [API reference](docs/guide/reference/api.md). Errors are JSON: `{"error": "..."}`.

## Sponsor

Tidemark is free and open source. If your team uses it, you can [sponsor its development](https://github.com/sponsors/nathan-nunana).

## License

Apache License 2.0. See [LICENSE](LICENSE).
