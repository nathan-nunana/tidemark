# API

Every endpoint the server serves. `--listen` serves all of them except the GitLab, GitHub and PagerDuty webhooks, which only the intake listener (`--intake-listen`) serves. The intake listener serves the writes and `/healthz`, and nothing that reads changes. Request and response bodies are JSON, and errors are `{"error": "..."}`.

Reads need a sign-in, either the browser's session or an agent token from the teams file as `Authorization: Bearer <token>`, and answer only what the reader's teams cover. Without sign-in, reads are answered only for requests addressed to `localhost`. Times are RFC 3339 in UTC. A `since` and `until` window is at most 31 days; every route that takes one answers 400 for a longer one.

## Writes

Agents, webhooks and CI send these, each with its own token or signature.

| Endpoint | What it does |
| --- | --- |
| `POST /v1/events` | Takes a JSON array of 1 to 1000 changes with `Authorization: Bearer <ingest token>`. Credentials are masked before storage. A change already stored under the same source and `raw_ref` counts as a duplicate, so agents can resend. Answers `202 {"accepted": n, "duplicates": m}` |
| `POST /v1/actors` | Agents send `[{"raw_ref", "actor"}]` from audit logs with the ingest token. Sets the actor of the Kubernetes change with that exact `raw_ref` while it is still `unknown`, and holds one whose change hasn't arrived for up to a day. Answers `202 {"attributed": n, "pending": m, "unchanged": k}` |
| `POST /v1/heartbeat` | Agents send `{"cluster", "audit", "extra_permissions"}` every 30 seconds with the ingest token: the cluster, its audit log readers, and what the agent can do beyond reading, such as `["patch deployments.apps"]`. Answers `{"previous": "<RFC 3339>"}`, or `null` the first time. A heartbeat more than 2 minutes after the last records a gap |
| `POST /v1/health-reports` | Agents send 1 to 1000 `{"cluster", "namespace", "workload_kind", "workload", "service", "status", "text", "at"}` with the ingest token when a workload's health moves. `status` is `healthy`, `affected`, `failing` or `gone`. Credentials in `text` are masked, and a report that repeats the latest is skipped. Answers `202 {"stored": n}` |
| `POST /v1/alerts` | Alertmanager's or Grafana's webhook, with `Authorization: Bearer <alert token>`. 1 to 1000 alerts. Keeps each alert's name, summary, severity, cluster, namespace, service, AWS account, generator URL, start and end, with credentials masked. A repeat is stored once. Answers `202 {"stored": n}` |
| `POST /v1/alerts/pagerduty` | PagerDuty's V3 webhook, signed in `X-PagerDuty-Signature`. Intake listener only. An incident that triggers, resolves or reopens is stored as an alert; other events answer `202 {"stored": 0}` |
| `POST /v1/terraform/applies` | The plan CI just applied, as `terraform show -json` prints it, with `Authorization: Bearer <Terraform token>`. Optional query values: `workspace`, `aws_account` (12 digits), `commit`, `pipeline_url` and `user`. Keeps each resource's address and action, never attribute values, and stores one infra change, `Apply to <workspace>: N to add, M to change, K to destroy`, joined to the commit and GitLab pipeline. An apply that changed nothing stores nothing. A repeat of the same plan is a duplicate. Answers `202 {"accepted", "duplicates"}` |
| `POST /v1/webhooks/gitlab` | GitLab's merge request, pipeline and deployment events, with the secret token in `X-Gitlab-Token`. Intake listener only. A project outside the hook's paths in the senders file answers 403 |
| `POST /v1/webhooks/github` | GitHub's push, pull request, workflow run and deployment events, signed in `X-Hub-Signature-256`. Intake listener only |

## Reads

| Endpoint | What it does |
| --- | --- |
| `GET /v1/changes` | Changes newest first. Filters: `since` (`2h` or RFC 3339, default `2h`), `until` (at most 31 days after `since`; every route that takes them answers 400 for a longer window), `source`, `cluster`, `namespace`, `service`, `aws_account`, `resource` (name or ARN), `actor`, `limit` (1 to 1000, default 200) |
| `GET /v1/changes/{id}` | One change |
| `GET /v1/gaps` | Times an agent wasn't heard from, overlapping `since` and `until` (as for changes): `{"gaps": [{"cluster", "from", "to"}]}`. `to` is left out while the agent is still silent |
| `GET /v1/health-spans` | Workload health overlapping `since` and `until` (as for changes), from at most 20,000 reports; a window with more answers 400: `{"spans": [{"cluster", "namespace", "workload_kind", "workload", "service", "project", "status", "text", "from", "to"}], "workloads": [{..., "status", "text", "since"}]}`. `to` is left out while a span is current, and `project`, the workload's `app.kubernetes.io/part-of` label, when it has none. `workloads` is each workload's state now. Scoped to the reader's namespaces |
| `GET /v1/service-links` | What the services file says each service depends on: `{"links": [{"from", "to"}], "projects": {"<service>": "<project>"}, "resources": {"<resource>": "<service>"}}`, sorted; `projects` holds only the services that name one, and `resources` every `resources:` entry with its service. Empty without `--services-file`. Every reader whose teams cover anything sees the whole file; someone in no team sees no links |
| `GET /v1/alerts` | Alerts firing between `since` and `until` (as for changes), at most 5,000; a window with more answers 400: `{"alerts": [{"id", "source", "name", "summary", "severity", "cluster", "namespace", "service", "aws_account", "url", "started_at", "ended_at", "finding"}]}`, oldest first. Labels an alert lacks are left out, and so is `ended_at` while it fires. `finding` is the latest one recorded, as below, when there is one. Scoped to the reader's teams |
| `GET /v1/alerts/{id}/causes` | The change sets before the alert, best first, at most 10: `{"alert", "since", "until", "causes": [{"change_set_id", "score", "late", "reasons": [{"rule", "points", "text"}], "changes"}]}`. Only changes the reader may see are ranked. `late` marks a change set that arrived after the alert started. 404 for an alert the reader can't see |
| `GET /v1/alerts/{id}/findings` | What people and agents recorded about the alert, latest first: `{"findings": [{"cause_change", "cause", "resolution", "recorded_by", "recorded_at"}]}`. `cause_change` is the id of the change that caused it. 404 for an alert the reader can't see |
| `POST /v1/alerts/{id}/findings` | Records a finding as the reader: `{"cause_change", "cause", "resolution"}`, at least one, each text at most 2,000 characters. `cause_change` must be a change the reader can see. Earlier findings stay. A signed-in person may post from Tidemark's own pages only; an agent needs `record: true` in the teams file. Answers `201` with the finding |
| `GET /v1/workloads/changes` | For `cluster`, `namespace`, `kind` (Deployment, StatefulSet or DaemonSet) and `name`: the change sets before the workload last went affected or failing within `since` (default `24h`), ranked as an alert's causes are: `{"health": {"status", "text", "since"}, "unhealthy_since", "since", "until", "causes": [...]}`. `health` is null and `unhealthy_since` left out when its agent hasn't reported it unhealthy; the causes are then ranked up to now. 404 for a namespace the reader can't see |
| `GET /v1/sources` | The rows of the Sources screen: `{"sources": [{"source", "name", "names_who", "how", "last_event", "last_heard", "offline", "extra_permissions", "retention_days"}]}`. `names_who` is `true`, `false` or `null` when it varies or isn't reported. Scoped to the reader's teams |
| `GET /v1/me` | Who is reading: `{"signed_in", "name", "admin", "teams"}` |
| `GET /v1/audit` | Admins only. The read audit log, newest first, between `since` and `until` (as for changes): `{"reads": [{"at", "reader", "subject", "path", "status"}]}`. `limit` 1 to 1000, default 200 |
| `GET /v1/agent-calls` | Admins only. What agents asked through `tm mcp`, newest first, between `since` and `until`: `{"calls": [{"at", "agent", "tool", "reads"}], "truncated"}`. Each read has its path, status and the answer it got, when 128 KiB or less. `limit` 1 to 200 calls, default 50 |
| `GET /v1/demo/replay` | The demo incident's service map, health spans and alerts, for the Replay screen. Only with `--demo`; otherwise 404 |
| `GET /healthz` | `{"status": "ok", "version": "...", "demo": false}`. On the intake listener only `{"status": "ok"}`, since it may face the internet |

## Sign-in

Only with sign-in set up.

| Endpoint | What it does |
| --- | --- |
| `GET /auth/login` | Sends the browser to the OIDC provider to sign in |
| `GET /auth/callback` | Where the provider sends the browser back; registered as the redirect URI |
| `POST /auth/logout` | Ends the session |
