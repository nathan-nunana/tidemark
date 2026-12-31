# Roadmap

This turns the milestones in the [design doc](design.md#milestones) into phases and slices of work. The design doc decides what Tidemark does. This file decides the order to build it in. Update both when the order or scope changes.

Each phase ends at a gate from the design doc. The next phase starts only once its gate is met. Each slice ends in something you can run, and gets its own task plan in `docs/superpowers/plans/` just before work on it starts. A large slice can ship in parts, each of which runs on its own.

## Approach

**Build the replay on demo data first.** v0.1 has to prove one thing: that people want to replay changes across AWS, GitLab and Kubernetes. The design doc also requires a built-in demo incident, because a new install has no history. So the first slices build the store, the API and the Replay screen against the demo incident from the product mock, before any real collector exists. That puts the main screen in front of early teams within weeks, and every collector after that only has to produce `ChangeEvent`s.

**Collectors come in order of value to the gate.** Kubernetes comes first, because every team has it. GitLab is next, because it is cheap (webhooks) and gives change sets their commit SHAs. CloudTrail comes last, because it needs AWS setup on the team's side and is the slowest to test.

**Abstractions arrive with their second user.** The `Collector` trait is extracted when GitLab joins Kubernetes, not before. The agent crate is created in the Kubernetes slice. Postgres arrives in v0.3, so all SQL stays portable from the start: plain types, no SQLite-only functions.

**Late data and gaps are part of the model from the first commit.** `observed_at` is stored next to `occurred_at`, timelines sort by `occurred_at`, and anything that arrives late is labelled. Correlation in v0.2 depends on this being right everywhere.

**Security ships inside v0.1, not after it.** Without OIDC set up, the server binds to `127.0.0.1` and reads need no sign-in. No v0.1 release goes out before the security slice is done.

**Testing:**

- Every slice adds unit tests next to the code.
- Collectors are tested against recorded payloads: Kubernetes watch events, GitLab webhooks and CloudTrail records.
- The agent also gets an integration test against a `kind` cluster in CI.
- Redaction has its own tests with real-looking tokens, which are the design doc's "masking tests in CI".
- The past incidents that early teams share become replay fixtures. In v0.2 they turn into the ranking test suite.

## Phase 0: Validate (before more code)

These are open questions from the design doc. They decide whether, and how, the rest goes ahead.

- Run changefeed on a non-production cluster for a week and list what it misses. If the list is short, contribute there instead.
- Agree scope with the KubeNx team, and whether they want to embed Tidemark.
- Check whether your employer or client allows open-sourcing this work. The repo stays private until this is settled.
- Find 3 to 5 teams for v0.1. Ask each one for 5 past incidents, and whether they can turn on Kubernetes audit logs.
- Decide on the final name.

**Gate:** changefeed's gap list justifies a separate project, and at least 3 teams have agreed to run v0.1.

## v0.1: Replay changes

| Slice | What it delivers | Done when |
| --- | --- | --- |
| 1. Change store and API | SQLite store with migrations, grouping into change sets on exact IDs, server-side redaction, `POST /v1/events` for agents, `GET /v1/changes` with the design doc's filters, 90-day retention | An event posted twice is stored once, and querying by service and time returns it with its change set |
| 2. Demo incident and Replay screen | The 30-minute checkout outage from the mock as a fixture loaded by `tidemark --demo`. Replay screen with service map, time slider, play and pause, change and failure markers, and "then and now". Changes screen with change sets and "Outside CI" marks. Web UI embedded in the binary | A new user sees the replay within 5 minutes of `docker run` |
| 3. Kubernetes agent | `tidemark-agent` crate. Watches workloads, Services, ConfigMaps, HPAs, Nodes and events with kube-rs. Diffs specs, keeps HMAC hashes of ConfigMap values, pushes to the server, resyncs after an outage and marks "found late" and gaps. Optional EKS audit log reader for actors | A rollout on a `kind` cluster shows up in the replay within seconds, with no Secret permission granted |
| 4. GitLab | Webhooks for merges, pipelines and deployments, checked against the webhook secret. `Collector` trait extracted. Change sets join on commit SHA and pipeline ID | A merge, its pipeline and the rollout it caused show as one change |
| 5. AWS CloudTrail | SQS consumer, a Terraform module for the EventBridge rule and queue, mapping of write events to kinds, and `LookupEvents` backfill at setup | A security group edit appears within about 5 minutes, with the role that made it |
| 6. Security | OIDC sign-in, team scopes on clusters, namespaces and AWS accounts, an audit log of reads, and per-source retention. Lift the loopback-only listen check and Host guard once reads need a sign-in. Sources screen with "can name who" and last event | A user scoped to one namespace can't see another's changes |
| 7. Packaging | Docker image, Helm chart for server and agent, install guide. The install checks for broader permissions and warns | A fresh install on EKS works by following the guide alone |

Slice 2 ships in two parts, and both are built. The first has the demo fixture, `--demo`, the embedded UI and the Changes screen. The second has the Replay screen and `GET /v1/demo/replay`, which serves the demo's service map and health timeline until the Kubernetes agent reports real health. Ranked causes and the "Go to the cause" button from the mock wait for v0.2.

Slice 3 ships in three parts. The first has the agent crate, its watches and diffs, ConfigMap hashing, pushing with retries, the RBAC manifest and the kind test. The second adds resync after an outage, with "found late" and gap marks. Restarts are covered by heartbeats: the server says when it last heard from the agent, and the agent reports what was written since, without a diff. The third adds the optional audit log reader for actors and Secret changes. EKS keeps its control-plane audit log only in CloudWatch Logs, so the agent reads it there, and self-managed clusters can post audit events to the agent as a webhook instead. Kubernetes Events describe health rather than spec changes, so they moved to a later part that records health. It is built: workload readiness from the objects already watched, with Warning Events as the reason, so Replay colours real workloads while they are unhealthy.

Slice 4 ships in two parts. The first lets a change carry several revisions and merges change sets that a change bridges. The second adds GitLab webhooks on a webhook-only listener, the `Collector` trait with GitLab as its first collector, and the rollout's link to its commit: a `tidemark.dev/revision` annotation or an image tag that is a full commit SHA.

Slice 5 ships in two parts, and both are built. The first has the server's SQS reader, the mapping of write calls to kinds, and a Terraform module for one account across regions. The second adds the `LookupEvents` backfill at setup. Many accounts arrive with packaging.

Slice 6 ships in two parts, and both are built. The first has OIDC sign-in, team scopes from a teams file, the read audit log, and the end of the loopback-only rule when sign-in is set up. The second adds per-source retention and the Sources screen, whose "can name who" for a cluster comes from the agent's heartbeat.

Slice 7 ships in two parts, and both are built. The first has the two images, the two Helm charts and a CI job that installs them in kind. Agents send to the server's intake listener, which never reads, so a cluster install works before sign-in is set up. The second adds the broader-permission check and the EKS install guide. The agent asks the API server about writes on what it watches and reads on Secrets, and its heartbeat carries the answer to the Sources screen. The guide hasn't been followed on a real EKS cluster yet, which the done-when asks for.

**Gate:** 3 teams keep v0.1 running for a month.

## v0.2: Explain alerts

- Alert webhooks at `/v1/alerts` for Alertmanager, Grafana and PagerDuty.
- Ranking with the design doc's scoring rules, weights in a config file, and the rules that fired shown with every result.
- Re-ranking at 5 and 15 minutes to catch late CloudTrail events.
- `services.yaml` for service mapping and dependencies.
- Terraform plan and apply output posted from CI, and the Argo CD collector.
- Slack summaries and PagerDuty notes.
- A ranking test suite built from the teams' past incidents.

**Gate:** the real cause ranks in the top 3 in at least 4 of 5 past incidents.

v0.2 started before v0.1's gate was met, with the parts ranking builds on.

| Slice | What it delivers | Done when |
| --- | --- | --- |
| 1. Service links | `services.yaml` with what each service depends on, `GET /v1/service-links`, and links on the Replay map that colour when both ends are unhealthy | A failing dependency shows its link to the service that needs it |
| 2. Alert webhooks | `/v1/alerts` for Alertmanager, Grafana and PagerDuty, stored with their labels and start time, and alert markers on Replay from real alerts | An Alertmanager alert appears on the slider at its start time |
| 3. Ranking | The design doc's scoring rules with weights in a config file, the rules that fired shown with each result, ranking that counts late events, and mapping of unlabelled workloads and AWS resources onto services in `services.yaml` | The demo incident ranks the security group edit first, with its reasons |
| 4. Ranking test suite | Past incidents from the teams as fixtures, scored in CI | The gate is measured on every change |
| 5. Terraform and Argo CD | Applied plans posted from CI, and the Argo CD collector | A Terraform apply and an Argo sync join the rollout they caused |
| 6. Notifications | Slack summaries and PagerDuty notes with the top causes, posted again at 5 and 15 minutes when late events change them | An alert's top 3 causes reach Slack within a minute |

Slice 1 is built. It names dependencies only; mapping moved to slice 3, where ranking first needs it. Slice 2 is built: Alertmanager, Grafana and PagerDuty. PagerDuty incidents name no cluster or namespace, so they are shown only to those who see everything until services can be mapped to teams. Slice 4 is built as a suite with sample cases; the gate is measured once the teams' past incidents are added as described in [ranking-cases.md](ranking-cases.md). Slice 6 is built: Slack posts and PagerDuty notes with the top 3 causes, checked again 5 and 15 minutes after the alert started and posted when late events change them. v0.2's slices are all built; its gate waits on the teams' past incidents. Slice 5 is built. CI posts the plan it applied, and only resource addresses and actions are kept; an apply joins its commit and GitLab pipeline. The agent watches Argo CD's Applications, and a rollout that Argo CD wrote during a sync joins it through the app's tracking label or annotation. Slice 3 is built. It ranks when the causes are asked for, so late events count at once; ranking again on its own at 5 and 15 minutes moved to slice 6, where results are posted.

## v0.3: Agents and scale

- MCP server (`tm mcp`, rmcp) with read-only tools: `list_changes`, `get_change`, `changes_before_alert` and `who_changed`. Agent tokens are scoped, and every call goes in the audit log. The Ask an agent screen shows these calls.
- The `tm` CLI for quick checks.
- Postgres backend.
- GitHub and Flux collectors, and Helm values diffs (off by default).
- Recent-changes panel for KubeNx through the API.

**Gate:** an external security review has passed. Our own review, with the threat model and the findings to fix first, is in [security-review.md](security-review.md).

| Slice | What it delivers | Done when |
| --- | --- | --- |
| 1. MCP server | `tm mcp` with the four read-only tools over stdio, agent tokens in the teams file scoped to teams, and every call in the read audit log | An agent asked about a firing alert gets its ranked causes, sees only its teams' changes, and each call is in the audit log |
| 2. Ask an agent | The Ask an agent screen, built from the audit log | An admin sees each call an agent made and what it got back |
| 3. `tm` CLI | `tm changes` and `tm causes` for a terminal, signed in with the same tokens | `tm changes --ns payments --since 2h` lists what changed there |
| 4. Postgres | `--database-url postgres://…`, with the same queries as SQLite and a Postgres copy of each migration | The test suite passes on both |
| 5. GitHub and Flux | GitHub webhooks and Flux Kustomization status | A GitHub push and a Flux reconcile join the rollout they caused |
| 6. Helm values diffs | Release values diffs from release Secrets in chosen namespaces, off by default, redacted before storage | A values change shows as a diff with no credential in it |
| 7. KubeNx panel | Recent changes for a workload through the API | KubeNx shows the changes before a workload went unhealthy |

Slice 1 is built. Agents are named in the teams file by their token's SHA-256 and read as the union of their teams, never as admins. `tm mcp` runs beside the agent and reads the REST API with its token. Slice 2 is built. The audit log keeps what each agent read answered, up to 128 KiB, and `tm` tags reads with their tool call, so the screen shows each question with its reads and answers. Slice 3 is built: `tm changes` and `tm causes` print text or the API's JSON, signed in with an agent token. People have no tokens of their own yet, so a terminal reads as an agent. Slice 4 is built: the store runs on SQLite or Postgres, chosen by `--database-url`, and `just test-postgres` runs the server's tests against Postgres 17 in Docker. The chart takes the Postgres URL from a Secret and then runs without a volume. Data isn't copied between the two. Slice 5 is built: GitHub's signed webhooks give pushes, merged pull requests, workflow runs and deployments with their commits, and the agent turns each new revision a Flux Kustomization applies into a change. Workloads Flux writes during a reconcile join it through Flux's labels, and the applied commit joins the push. Slice 6 is built: with `helm.namespaces` set, the agent reads Helm's release Secrets in those namespaces only, and each finished install, upgrade or rollback becomes a change whose diff shows the chart and the values paths that changed, never a value. Workloads Helm writes during it join through Helm's annotations. Slice 7 is in two parts. The first is built: `GET /v1/workloads/changes` ranks the change sets before a workload last went unhealthy, for a client that shows workloads, signed in with an agent token. The second, the panel in KubeNx, lives in the KubeNx repository.

## v1.0: Stable

- Stable API and event schema, with a tested upgrade path between versions.
- Docs, including a guide to writing a collector.
- At least 3 maintainers, so that one person burning out doesn't stall the project.

## Dates

There are no dates yet, because they depend on how many hours a week go into the project. Set them after the changefeed trial.
