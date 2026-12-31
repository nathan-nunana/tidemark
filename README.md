<p align="center"><img src="docs/assets/logo.svg" width="72" height="72" alt=""></p>

# Tidemark

Tidemark shows what changed outside your Kubernetes cluster and what it broke inside. It links AWS, GitLab, GitHub, Terraform, Argo CD, Flux and Helm changes to their effect in Kubernetes, groups related events into one change, and replays an incident on a time slider. AI agents can ask the same questions through MCP.

Tidemark is in early development. The plan, scope and trade-offs are in the [design doc](docs/design.md), and the docs in [`docs/guide`](docs/guide/introduction.md) cover trying it, installing it and connecting each source. Start with the [Quickstart](docs/guide/quickstart.md).

"Tidemark" is a working name.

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
| `docs/guide` | The user docs, built with mdBook by `just docs` |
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

To see Tidemark with data before any source is connected, start it with the built-in demo incident, a 30-minute checkout outage that ends when the server starts:

```bash
cargo run -p tidemark-server -- --demo
```

Then open http://127.0.0.1:7800. The demo uses an in-memory database, so it never touches `tidemark.db`. Debug builds serve the UI from `web/dist`, so run `pnpm build` in `web` first.

## The tm CLI

`tm` reads a running server. Without a token it reaches a server without sign-in at `http://127.0.0.1:7800`. With sign-in on, set `TIDEMARK_TOKEN` to an agent token from the teams file and `TIDEMARK_URL` to the server it is for; `tm` refuses a token without a URL.

```bash
cargo run -p tidemark-cli -- changes --ns payments --since 2h
cargo run -p tidemark-cli -- causes CheckoutErrors
```

## Server settings

| Flag | Environment variable | Default |
| --- | --- | --- |
| `--listen` | `TIDEMARK_LISTEN` | `127.0.0.1:7800`. Loopback addresses only, unless sign-in is set up or `--demo` is on |
| `--database-url` | `TIDEMARK_DATABASE_URL` | `sqlite://tidemark.db?mode=rwc`. Or `postgres://user:password@host/db` for Postgres |
| `--senders-file` | `TIDEMARK_SENDERS_FILE` | None. The SHA-256 of each cluster's agent token, each CI job's Terraform token and each GitLab hook's secret, with the cluster, AWS accounts or GitLab paths each may write for. See [deploy/senders.example.yaml](deploy/senders.example.yaml) |
| `--ingest-token` | `TIDEMARK_INGEST_TOKEN` | None. One token that writes for any cluster and source; prefer `--senders-file`. Without either, `POST /v1/events` answers 503 |
| `--intake-listen` | `TIDEMARK_INTAKE_LISTEN` | None. Address for what agents, GitLab and GitHub send: `/v1/events`, `/v1/actors`, `/v1/heartbeat`, `/v1/health-reports`, `/v1/webhooks/gitlab`, `/v1/webhooks/github`, `POST /v1/alerts`, `/v1/alerts/pagerduty`, `/v1/terraform/applies`, and `/healthz` for probes. Nothing there reads changes, so it may face the network while `--listen` stays on loopback |
| `--gitlab-webhook-secret` | `TIDEMARK_GITLAB_WEBHOOK_SECRET` | None. One secret token every GitLab webhook may send, for any project; prefer one per hook in `--senders-file`. Needs `--intake-listen`; without either, GitLab webhooks answer 503 |
| `--github-webhook-secret` | `TIDEMARK_GITHUB_WEBHOOK_SECRET` | None. The secret GitHub signs each webhook with. Needs `--intake-listen`; without it, GitHub webhooks answer 503 |
| `--alert-token` | `TIDEMARK_ALERT_TOKEN` | None. The bearer token Alertmanager and Grafana send to `POST /v1/alerts`. Without it, alerts answer 503 |
| `--slack-webhook-url` | `TIDEMARK_SLACK_WEBHOOK_URL` | None. A Slack incoming webhook. Each firing alert's top 3 causes are posted there within 15 seconds, and again 5 and 15 minutes after it started when they change. Every alert goes there, whatever the teams |
| `--pagerduty-api-token` | `TIDEMARK_PAGERDUTY_API_TOKEN` | None. A PagerDuty REST API key. PagerDuty incidents get a note with their top 3 causes, posted again as for Slack. Needs `--pagerduty-from` |
| `--pagerduty-from` | `TIDEMARK_PAGERDUTY_FROM` | The email of the PagerDuty user the notes are written as |
| `--pagerduty-api-url` | `TIDEMARK_PAGERDUTY_API_URL` | `https://api.pagerduty.com`; `https://api.eu.pagerduty.com` for an EU account |
| `--terraform-token` | `TIDEMARK_TERRAFORM_TOKEN` | None. One bearer token CI may send to `POST /v1/terraform/applies`, for any AWS account; prefer one per CI job in `--senders-file`. Without either, applies answer 503 |
| `--pagerduty-webhook-secret` | `TIDEMARK_PAGERDUTY_WEBHOOK_SECRET` | None. The secret PagerDuty signs its webhooks with. Needs `--intake-listen`; without it, PagerDuty webhooks answer 503 |
| `--retention-days` | `TIDEMARK_RETENTION_DAYS` | `90` |
| `--source-retention` | `TIDEMARK_SOURCE_RETENTION` | None. Days per source that override `--retention-days`, such as `kubernetes=30,cloudtrail=180`. Agent gaps follow the Kubernetes value |
| `--services-file` | `TIDEMARK_SERVICES_FILE` | None. What each service depends on, drawn as links on the Replay map and used by ranking, and the workloads and AWS resources without a label or tag that belong to each. See `deploy/services.example.yaml`. Read at startup |
| `--ranking-file` | `TIDEMARK_RANKING_FILE` | None, which means the defaults in `deploy/ranking.example.yaml`: the ranking rules' weights, the window before an alert, and which actors are automation. Read at startup |
| `--demo` | `TIDEMARK_DEMO` | Off. Loads the demo incident into an in-memory database. Can't be combined with `--database-url`, `--intake-listen` or any write token, so nothing can write to it. Without `--services-file` or `--ranking-file` it may listen on any address, as in a container |

Set `RUST_LOG` to change the log level, for example `RUST_LOG=debug`. Logs are JSON.

## Sources screen

The Sources screen, and `GET /v1/sources`, list each Kubernetes cluster, each AWS account CloudTrail has sent changes from, GitLab and GitHub. Each row says whether its changes name who made them, when Tidemark last heard of one, and how long they are kept. A cluster names who only when its agent reads the audit log, and agents say so in their heartbeats. An agent that misses its heartbeats is shown as offline. An agent that can do more than read what it watches, such as write Deployments or read Secrets, lists those permissions, and the row shows them in amber. Signed-in users only see the rows their teams cover.

## Sign-in and teams

Without sign-in, anyone who can reach the server reads every change, so it only listens on loopback. To serve a team, register Tidemark with your OIDC provider, with `<public-url>auth/callback` as the redirect URI, and set all of these:

| Flag | Environment variable | What it is |
| --- | --- | --- |
| `--oidc-issuer` | `TIDEMARK_OIDC_ISSUER` | The provider's issuer URL, which serves `/.well-known/openid-configuration` |
| `--oidc-client-id` | `TIDEMARK_OIDC_CLIENT_ID` | The client ID |
| `--oidc-client-secret` | `TIDEMARK_OIDC_CLIENT_SECRET` | The client secret |
| `--public-url` | `TIDEMARK_PUBLIC_URL` | Where users reach Tidemark, ending in `/`, such as `https://tidemark.example.com/`. HTTPS unless it's a loopback address |
| `--teams-file` | `TIDEMARK_TEAMS_FILE` | Which groups read which clusters, namespaces, AWS accounts, GitLab paths and GitHub repositories. See `deploy/teams.example.yaml` |
| `--oidc-scopes` | `TIDEMARK_OIDC_SCOPES` | `openid,email,profile`. Okta and Dex only send groups when you add `groups` |

Then `--listen` may be any address, and every page and read needs a sign-in. Sessions last 12 hours, or end after an hour unused. Each user sees the changes their teams cover, and someone in no team sees nothing. Groups come from the ID token's `groups` claim, or from userinfo when the token has none. The teams file is read at startup, so restart the server after changing it.

Every signed-in request under `/v1` is written to the read audit log with the user, path and status. People are named by their verified email, else their username, and each of their reads also carries their OIDC `subject`, which they can't change. Admins read it at `GET /v1/audit`. It expires with `--retention-days`. `--demo` can't be combined with sign-in.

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

`tidemark-agent` watches Deployments, StatefulSets, DaemonSets, Services, ConfigMaps, HorizontalPodAutoscalers and Nodes, and posts their spec changes to the server. It also watches Argo CD's Applications when the cluster serves them, and posts each finished sync. It starts with a list of what exists and reports only what changes after that. It reads its cluster from the pod's service account or from `KUBECONFIG`.

| Flag | Environment variable | What it is |
| --- | --- | --- |
| `--server-url` | `TIDEMARK_SERVER_URL` | The server's intake URL. `https://`, or `http://` only to the agent's own pod or a Service in its cluster, such as `http://tidemark.tidemark.svc:7801`. Redirects aren't followed |
| `--ingest-token` | `TIDEMARK_INGEST_TOKEN` | This cluster's token, whose hash the server's `--senders-file` lists under the same `--cluster` |
| `--cluster` | `TIDEMARK_CLUSTER` | The name the cluster is shown under |
| `--hmac-key` | `TIDEMARK_HMAC_KEY` | 32 bytes or more, for example from `openssl rand -hex 32`. Keep it the same across restarts |
| `--audit-log-group` | `TIDEMARK_AUDIT_LOG_GROUP` | Optional. An EKS cluster's CloudWatch Logs group, such as `/aws/eks/prod/cluster`. Needs the cluster's `audit` log type turned on, and `logs:FilterLogEvents` on the group through IRSA or Pod Identity |
| `--audit-listen` | `TIDEMARK_AUDIT_LISTEN` | Optional. Address to receive audit events on over HTTPS as the API server's audit webhook, such as `0.0.0.0:7900`. Needs `--audit-token`, `--audit-tls-cert` and `--audit-tls-key` |
| `--audit-token` | `TIDEMARK_AUDIT_TOKEN` | Bearer token the audit webhook sends, set as the user token in the webhook's kubeconfig |
| `--audit-tls-cert` | `TIDEMARK_AUDIT_TLS_CERT` | PEM certificate chain the audit intake serves; the webhook kubeconfig's `certificate-authority` must trust it |
| `--audit-tls-key` | `TIDEMARK_AUDIT_TLS_KEY` | PEM private key for `--audit-tls-cert` |
| `--ready-file` | `TIDEMARK_READY_FILE` | Optional. A file the agent writes once the server accepts its first heartbeat, and removes at startup. `tidemark-agent --check-ready <file>` exits 0 when it exists, which the chart uses as its readiness probe |

The agent's Helm chart creates its ServiceAccount and ClusterRole: get, list and watch on those seven types, on Argo CD's Applications and on Events, plus list on namespaces, with no access to Secrets or Pods and no write access. At startup the agent asks the API server whether it can do more, across all namespaces, and logs a warning that lists any write on those types or on Applications, or read on Secrets, it has. It also asks each namespace's rules, so a Role that lets it write one of those types or read Secrets in one namespace shows as `write deployments in <namespace>` or `read secrets in <namespace>`, except Secret reads in the namespaces Helm values diffs are on for. If some namespace can't be checked, the agent says so rather than reporting nothing. The Sources screen names a namespace only to readers whose teams cover it. ConfigMap values are replaced by keyed hashes as soon as they are read, so a diff says which key changed but never shows a value. Helm values diffs are off by default: `helm.namespaces` grants read on Secrets in those namespaces only, the agent decodes only Helm's release Secrets there, and their values get the same treatment.

The watch API doesn't say who made a change, so the actor is `unknown` unless the agent reads the cluster's audit log. EKS writes its control-plane audit log only to CloudWatch Logs, so on EKS that means `--audit-log-group`. A self-managed cluster can post audit events to `--audit-listen`; the agent chart's `auditWebhook` values set it up, and [Watch another cluster](docs/guide/install/another-cluster.md#a-cluster-that-isnt-on-eks) shows the policy, a certificate and the webhook config. The intake serves HTTPS only, because the API server reads the webhook config as a kubeconfig and client-go sends a kubeconfig's token only over TLS: with an `http://` server, every batch arrives without its token and is refused. An actor attaches to a change only when the audit event names the same object at the same `resourceVersion`. A `kubectl scale` also has to match the replica count it asked for, because Kubernetes records no write time for a scale. Audit policies usually log ConfigMaps at Metadata level, without one, so their actors stay `unknown`. Secret writes come from the audit log too, as changes that name the Secret and who wrote it, never its value.

The agent also reports each workload's health from its ready, desired and updated pod counts, with the first Warning Event that explains any trouble. A workload is failing when no pod it wants is ready, and affected when some aren't or when a rollout's new pods fail while old ones still serve. The Replay screen colours it for as long as it was unhealthy.

## API

| Endpoint | What it does |
| --- | --- |
| `POST /v1/events` | Takes a JSON array of 1 to 1000 changes with `Authorization: Bearer <ingest token>`. Credentials are masked before storage. A change already stored under the same source and `raw_ref` counts as a duplicate, so agents can resend. Answers `202 {"accepted": n, "duplicates": m}` |
| `POST /v1/actors` | Agents send `[{"raw_ref", "actor"}]` from audit logs with the ingest token. Sets the actor of the Kubernetes change with that exact `raw_ref` while it is still `unknown`, and holds one whose change hasn't arrived for up to a day. Answers `202 {"attributed": n, "pending": m, "unchanged": k}` |
| `GET /v1/changes` | Changes newest first. Filters: `since` (`2h` or RFC 3339, default `2h`), `until` (at most 31 days after `since`; every route that takes them answers 400 for a longer window), `source`, `cluster`, `namespace`, `service`, `aws_account`, `resource` (name or ARN), `actor`, `limit` (1 to 1000, default 200) |
| `GET /v1/changes/{id}` | One change |
| `POST /v1/heartbeat` | Agents send `{"cluster", "audit", "extra_permissions"}` every 30 seconds with the ingest token: the cluster, its audit log readers, and what the agent can do beyond reading, such as `["patch deployments.apps"]`. Answers `{"previous": "<RFC 3339>"}`, or `null` the first time. A heartbeat more than 2 minutes after the last records a gap |
| `GET /v1/gaps` | Times an agent wasn't heard from, overlapping `since` and `until` (as for changes): `{"gaps": [{"cluster", "from", "to"}]}`. `to` is left out while the agent is still silent |
| `POST /v1/health-reports` | Agents send 1 to 1000 `{"cluster", "namespace", "workload_kind", "workload", "service", "status", "text", "at"}` with the ingest token when a workload's health moves. `status` is `healthy`, `affected`, `failing` or `gone`. Credentials in `text` are masked, and a report that repeats the latest is skipped. Answers `202 {"stored": n}` |
| `GET /v1/health-spans` | Workload health overlapping `since` and `until` (as for changes), from at most 20,000 reports; a window with more answers 400: `{"spans": [{"cluster", "namespace", "workload_kind", "workload", "service", "status", "text", "from", "to"}], "workloads": [{..., "status", "text", "since"}]}`. `to` is left out while a span is current. `workloads` is each workload's state now. Scoped to the reader's namespaces |
| `GET /v1/service-links` | What the services file says each service depends on: `{"links": [{"from", "to"}]}`, sorted. Empty without `--services-file`. Every reader whose teams cover anything sees the whole file; someone in no team sees no links |
| `POST /v1/alerts` | Alertmanager's or Grafana's webhook, with `Authorization: Bearer <alert token>`. 1 to 1000 alerts. Keeps each alert's name, summary, severity, cluster, namespace, service, AWS account, generator URL, start and end, with credentials masked. A repeat is stored once. Answers `202 {"stored": n}` |
| `POST /v1/terraform/applies` | The plan CI just applied, as `terraform show -json` prints it, with `Authorization: Bearer <Terraform token>`. Optional query values: `workspace`, `aws_account` (12 digits), `commit`, `pipeline_url` and `user`. Keeps each resource's address and action, never attribute values, and stores one infra change, `Apply to <workspace>: N to add, M to change, K to destroy`, joined to the commit and GitLab pipeline. An apply that changed nothing stores nothing. A repeat of the same plan is a duplicate. Answers `202 {"accepted", "duplicates"}` |
| `POST /v1/alerts/pagerduty` | PagerDuty's V3 webhook, signed in `X-PagerDuty-Signature`. Intake listener only. An incident that triggers, resolves or reopens is stored as an alert; other events answer `202 {"stored": 0}` |
| `GET /v1/alerts` | Alerts firing between `since` and `until` (as for changes), at most 5,000; a window with more answers 400: `{"alerts": [{"id", "source", "name", "summary", "severity", "cluster", "namespace", "service", "aws_account", "url", "started_at", "ended_at"}]}`, oldest first. Labels an alert lacks are left out, and so is `ended_at` while it fires. Scoped to the reader's teams |
| `GET /v1/workloads/changes` | For `cluster`, `namespace`, `kind` (Deployment, StatefulSet or DaemonSet) and `name`: the change sets before the workload last went affected or failing within `since` (default `24h`), ranked as an alert's causes are: `{"health": {"status", "text", "since"}, "unhealthy_since", "since", "until", "causes": [...]}`. `health` is null and `unhealthy_since` left out when its agent hasn't reported it unhealthy; the causes are then ranked up to now. 404 for a namespace the reader can't see |
| `GET /v1/alerts/{id}/causes` | The change sets before the alert, best first, at most 10: `{"alert", "since", "until", "causes": [{"change_set_id", "score", "late", "reasons": [{"rule", "points", "text"}], "changes"}]}`. Only changes the reader may see are ranked. `late` marks a change set that arrived after the alert started. 404 for an alert the reader can't see |
| `GET /v1/demo/replay` | The demo incident's service map, health spans and alert, for the Replay screen. Only with `--demo`; otherwise 404 |
| `GET /healthz` | `{"status": "ok", "version": "...", "demo": false}`. On the intake listener only `{"status": "ok"}`, since it may face the internet |

Errors are JSON: `{"error": "..."}`.

## License

Apache License 2.0. See [LICENSE](LICENSE).
