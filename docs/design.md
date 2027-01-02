# Tidemark: open-source change intelligence

Design doc · Draft · 2026-12-30 · Nathan

This copy of the design doc lives with the code. Change it in the same pull request as the behaviour it describes.

## Summary

Tidemark is an open-source tool that shows **what changed outside your cluster and what it broke inside**. It connects AWS, GitLab and Terraform changes to Kubernetes, groups related events into one change, and replays the result on a time slider. It works next to any monitoring stack and lets AI agents ask the same questions through MCP.

Tidemark is a working name. Several GitHub projects already use it, so the final name is still open.

## Problem and why now

During an incident, engineers spend the first stretch of time working out what changed. The answer is spread across places that don’t talk to each other:

- **Kubernetes:** rollouts, ConfigMap and Secret edits, scaling, and node changes. Events expire after about an hour by default.
- **AWS:** IAM, security groups, WAF rules and RDS parameters in CloudTrail. The console keeps 90 days of management events and has no per-resource timeline.
- **Helm and GitOps:** releases and Argo CD or Flux syncs.
- **Git and CI:** merges, pipeline runs and image tags.

Kubernetes changes alone are well covered: Radar already shows a timeline with diffs. The harder question crosses the boundary, such as a security group edit or a Terraform apply that makes pods fail minutes later. Paid platforms cover parts of this. Among open-source tools, changefeed is the closest, and it is only weeks old.

Why now: AI agents are moving into incident response, and “what changed in the last two hours?” is one of the first things they need answered.

## Goals and non-goals

**Goals**

1. Connect changes in AWS, GitLab and Terraform to their effect in Kubernetes.
2. Show one release as one change, not as a separate merge, pipeline, sync and rollout.
3. Make the time slider the main screen: drag back to the minute before it broke and press play.
4. For any alert, rank the changes before it and explain each score.
5. Start with one server and one small agent per cluster, with no extra database.
6. Let agents query it safely through MCP.
7. Open source under Apache 2.0.

**Non-goals**

- A general Kubernetes UI. Radar, Headlamp and KubeNx already do that.
- Storing metrics, logs or traces. Tidemark links to Grafana, OpenObserve or Datadog instead.
- Alerting on its own. It receives alerts; it doesn’t fire them.
- Rolling back or changing anything in v1.
- Multi-tenant SaaS in v1.

**Success measures (proposed)**

- Three teams keep v0.1 running for a month.
- The real cause ranks in the top 3 in at least 4 of 5 past incidents used as tests. The test suite in `crates/tidemark-server/ranking-cases/` measures it on every change; see [ranking-cases.md](ranking-cases.md).
- A new user sees the demo incident replay within 5 minutes of installing.

## Users and key use cases

| User | Use case | What they get |
| --- | --- | --- |
| On-call engineer | An alert fires at 02:00 | The changes in the 60 minutes before it, ranked, with links to the diff or CloudTrail event |
| Platform / DevOps engineer | “Who touched the prod security group?” | Every change to that resource, with who and when. For Kubernetes objects, “who” needs audit logs |
| AI agent (Claude Code, HolmesGPT, Cursor) | First step of an investigation | Structured changes via MCP, scoped and redacted |
| Team lead / SRE | Weekly review or postmortem | A change log per service, exportable to the postmortem |
| Kubernetes client (KubeNx, Headlamp) | Pod detail view | A “recent changes” panel through the API |

## Requirements

**Functional**

1. Ingest Kubernetes, AWS and GitLab changes in v0.1; Terraform and Argo CD in v0.2.
2. Normalise every change into one event schema and group related events into change sets (see Data model).
3. Replay any recorded period on a time slider, with play, pause and markers for changes and failures.
4. Store 90 days of changes by default, with retention set per source.
5. Search and filter by time, source, cluster, namespace, service, AWS account, resource and actor.
6. Show before and after for Kubernetes objects. Secret values are never stored, and the only Secrets read are Helm's release Secrets in namespaces chosen for values diffs.
7. Accept alerts from Alertmanager, Grafana and PagerDuty, and update the ranking when late events arrive.
8. Ship with a built-in demo, because real history only starts at install: an incident and the two hours around it, with every source, two clusters, alerts from each alert source, an agent outage and agent questions, so every screen has something to show.

**Non-functional**

- **Footprint:** single binary; SQLite for small setups, Postgres for larger ones.
- **Scale target for v1:** 10 clusters and 20 AWS accounts per install. This is an assumption to validate with early users.
- **Least privilege:** no write access to clusters or AWS resources. The one exception is deleting messages from Tidemark’s own queue after reading them.
- **Security from v0.1:** SSO (OIDC), team scopes and an audit log ship in the first release, free.
- **Latency:** Kubernetes changes visible within seconds. CloudTrail events take about 5 minutes on average, not guaranteed.
- **Gaps are visible:** if an agent was offline, the timeline marks the gap and labels changes found later.

## Architecture

Tidemark is one server plus a small agent per cluster. The server redacts incoming events, groups the related ones into change sets, and stores them. Ranking and replay both work on change sets, not raw events.

```mermaid
flowchart LR
  subgraph sources[Sources]
    k8s[Kubernetes agent<br/>watch API, one per cluster]
    audit[Kubernetes audit log<br/>who made each change]
    ct[AWS CloudTrail<br/>EventBridge to SQS queue]
    git[GitLab, Terraform<br/>webhooks and CI output]
    alerts[Alert webhooks<br/>Alertmanager, Grafana]
  end
  subgraph server[Tidemark server]
    ingest[Ingest and redact<br/>one schema, no secrets] --> group[Group<br/>one change set per release]
    group --> store[Change store<br/>SQLite or Postgres]
    store --> rank[Rank causes<br/>reruns on late events]
    rank --> api[API<br/>REST, SSO, audit log]
  end
  subgraph consumers[Consumers]
    ui[Web UI]
    cli[CLI, tm]
    mcp[MCP server, read-only]
    int[Integrations<br/>KubeNx, Slack, Backstage]
  end
  k8s & audit & ct & git --> ingest
  alerts --> rank
  api --> ui & cli & mcp & int
```

Alerts go straight to ranking, which reads the store and runs again when late events arrive. AWS events wait in a queue that Tidemark reads from, so AWS needs no inbound route to a server behind a VPN. Every consumer, including the web UI, uses the same API.

The store runs the same queries on SQLite and Postgres through sqlx's `Any` driver, and `--database-url` picks one. Each database has its own migrations folder, because their column types differ: Postgres starts from one migration with the whole schema, numbered after the last SQLite one, so later migrations take the same number in both. Writes that group events into change sets take a lock first, `BEGIN IMMEDIATE` on SQLite and a transaction advisory lock on Postgres, so two servers or two requests never split one release into two change sets. Logs and errors print the database URL without its credentials or query. The server warns at startup when a Postgres database off loopback isn't reached with `sslmode=verify-full`, judged from the options sqlx parses. Postgres refuses some text SQLite takes, so the store makes it storable rather than drop the change it belongs to: a NUL character becomes U+FFFD, a revision too long to index is dropped, and a service name is cut to 1 KB. Any other value Postgres refuses answers 400, so an agent drops that item instead of resending its batch forever.

## Data model

Every source becomes one `ChangeEvent`. Keeping one schema is what makes cross-source timelines and correlation possible.

| Field | Type | Example |
| --- | --- | --- |
| id | ULID | 01JH… |
| occurred_at | timestamp (UTC) | 2026-12-30T02:14:07Z |
| source | enum | kubernetes, cloudtrail, gitlab, github, terraform, argocd, flux, helm |
| kind | enum | deploy, config, scale, iam, network, secret, infra |
| action | string | update, create, delete, rollback |
| actor | string | user, role ARN or service account; “unknown” without Kubernetes audit logs |
| target | object | cluster, namespace, resource type, name, AWS account, region, ARN |
| service | string | Taken from labels, tags or a mapping file |
| summary | string | “image web:1.42 → web:1.43” |
| diff | JSON patch, optional | Spec and ConfigMap changes; ConfigMap values shown only as “changed” |
| risk | int 0–100 | How risky this kind of change is, set by rules |
| links | list of URLs | PR, pipeline run, CloudTrail event, Argo app |
| raw_ref | string | Pointer to the original event, not a copy |
| observed_at | timestamp (UTC) | When Tidemark received it; shows late events |
| revisions | list of strings, up to 8 | Exact IDs: a commit SHA, an image digest (`sha256:…`) or a pipeline (`gitlab-pipeline:<host>/<project path>/<id>`) |
| found_late | bool | The collector found it after the fact, so `occurred_at` may be only when it was found |
| change_set_id | ULID | The change set this event belongs to |

**Change sets.** Events join one change set when they share any one revision: a commit SHA, image digest, pipeline ID or Argo CD revision. An event can carry several, such as a pipeline’s commit and pipeline ID, so an event that shares revisions with two change sets merges them into the older one. Events that only look related, such as the same service within 10 minutes, are labelled “possibly related” and never merged silently.

**Service mapping and dependencies.** Tidemark reads `app.kubernetes.io/name` labels and AWS tags first, then a `services.yaml` file for the rest. That file also lists what each service depends on, such as `checkout` depending on `orders-db`, because the cause is often upstream.

The file, given with `--services-file`, names dependencies so far. Each service lists what it `depends_on`, by the names the Replay map shows: a workload's label, else its workload name, and an AWS resource's name. Nothing is guessed from traffic or config, so without the file there are no links. The map reads left to right as the file does: a service, then what it depends on, then AWS resources and other things outside the cluster on the right. Columns are worked out over the whole map, not app by app: each service sits one column left of the deepest thing it depends on, and a service that depends on nothing inside the cluster sits just right of the nearest service that depends on it, so its links don't skip columns. Apps are rows, so a link between apps runs down or up but never left. A link is one curve from the right side of a service's circle to the left side of the circle of what it calls; AWS resources and Terraform workspaces nothing calls share the last column, so a link between them bows out to the right. It ends in an arrow at what is depended on, and an arrow means only that: the key calls it **Calls**. Nothing moves along a link, because a change spreads against the arrow, from what was changed to what calls it, and a line that points one way and moves the other reads backwards. A change shows on its card instead. Links of the selected card are blue and a link between two unhealthy cards is red or orange. The map adds a node for anything the file names that nothing else did. Every reader whose teams cover anything sees the whole file, because its entries have no cluster or namespace to scope by; someone in no team sees no links, as they see no changes. A service can also list its `resources`: workload names, AWS resource names and ARNs that carry no label or tag naming it. Ranking reads a change's service from its source first and from that list next; a resource belongs to one service at most.

**Apps group the map.** A service can name the app it is part of with `project`. The map draws a box per app. Columns are shared by all apps and rows count within each box: going from the first column on, a node takes the row nearest the average of the rows of what leads into it in its box, so a repository, what it deploys and what that calls line up along one row where they can. A link between apps is drawn like any other and may cross another box rather than detour round it. A node's app is the file's `project` first, then its workload's `app.kubernetes.io/part-of` label, which the agent sends with each health report, then its namespace. A node with none of these, such as an AWS resource, joins the app of what depends on it, following the chain, when that is one app, and a shared group otherwise. When no node names an app, nothing is grouped. Apps linked to other apps come first, those with trouble anywhere in the window first among them, then the shared group, then apps that stand alone, so links between apps stay short. The order holds while the replay plays. A box's heading says Failing or Affected, with its badge, while something in it is.

## Collectors

Collectors are the product: Tidemark is only useful once it sees the systems a team uses. Each collector is a plugin behind one Rust trait, `Collector`, so the community can add more. A collector turns one record its source delivers, such as a watch event or a webhook body, into changes. Fetching the records stays outside the trait, so each collector is tested against recorded records alone.

| Collector | How it reads | Permissions | Ships in |
| --- | --- | --- | --- |
| Kubernetes objects | Watch API on workloads, Services, ConfigMaps, HPAs, Nodes and events | get, list, watch; no access to Secrets | v0.1 |
| Kubernetes audit log | Reads API server audit events for who made a change, and for the fact that a Secret changed | Read on the audit log (CloudWatch Logs on EKS) | v0.1, optional |
| AWS CloudTrail | EventBridge rule sends write events to an SQS queue, which Tidemark reads | Receive and delete on that one queue | v0.1 |
| GitLab | Webhooks for merges, pipelines and deployments | Webhook secret | v0.1 |
| Terraform | The applied plan's JSON, posted from CI | None in the cluster | v0.2 |
| Argo CD | The agent watches each Application's last sync operation | Read on Applications | v0.2 |
| GitHub | Webhooks for pushes, merged pull requests, workflow runs and deployments | Webhook secret | v0.3 |
| Flux | The agent watches each Kustomization's status | Read on Kustomizations | v0.3 |
| Helm values diff | Reads release Secrets, which can contain credentials, and sends only which values changed | get, list and watch on Secrets in chosen namespaces, off by default | v0.3 |
| Feature flags | Webhooks | Webhook secret | Later |

**Kubernetes “who” needs audit logs.** The watch API returns the object, not the person who changed it. Without audit logs, Tidemark shows the actor as “unknown” instead of guessing. The agent reads audit events from CloudWatch Logs on EKS, where the control-plane audit log is only available there, or receives them as the API server's audit webhook on self-managed clusters. The webhook intake serves HTTPS, because the API server sends the webhook's token only over TLS. The API server runs on the node's network, where Service names don't resolve, so the agent chart gives the webhook a Service with a fixed cluster IP, which the certificate and the webhook config name. An audit event names the actor of a change only when its object and `resourceVersion` match the change's exactly and the request wrote the object (dry runs and no-op updates answer with an earlier version), and the agent sends that pair to the server, which fills in the actor on the stored change. A delete matches on the object's UID instead, because most kinds answer a delete with a status that names only the UID. A scale is the one exception: Kubernetes records no write time for the scale subresource, so a scale names its actor only on a change that set replicas, and nothing else, to exactly the count the scale asked for. That is wrong only if an earlier scale to the same count lost its audit event and a scale that changed nothing followed. Audit policies log ConfigMaps and Secrets at Metadata level, without a `resourceVersion`, so ConfigMap actors stay “unknown”. A Secret write becomes a change of its own, with the Secret's name, who wrote it and when, and no value.

**Health comes from workload status and Warning Events.** The agent reads each Deployment, StatefulSet and DaemonSet's ready, desired and updated pod counts from the objects it already watches, and also watches Warning Events, which needs get, list and watch on Events and no access to Pods. A workload is healthy when its pods are ready, failing when none are, and affected when only some are, or when old pods still serve while a rollout's new pods raise warnings. The text quotes the counts and the first Warning Event that explains the trouble, within 10 minutes. Later warnings only keep it fresh, because repeats name other pods and addresses. The agent can't read Pods to follow their owners, so an Event about a pod or ReplicaSet is matched to its workload by the names controllers give them. Only transitions are sent, each with the workload's `app.kubernetes.io/part-of` label when it has one, which groups the Replay map by app. Warning Events are written by the components that see trouble, but also by anyone who may create Events in the namespace, so such a user can mark a rolling-out workload affected and choose the text shown; ready counts come from the workload's own status. The server masks credentials in the text, as for changes, and the Replay screen colours a workload while it was unhealthy, next to the change before it. Health keeps each workload's latest state past retention, so a workload that failed long ago and never recovered still shows failing.

**Agents, GitLab, GitHub and alerting tools send to their own listener.** `--intake-listen` serves only what agents, GitLab, GitHub, Alertmanager, Grafana and PagerDuty send, and a health check: no route there reads changes, so it can face the network while the read API stays on loopback until sign-in is set up. Agent requests carry their cluster's ingest token, over HTTPS or, inside the agent's own cluster, plain HTTP to a `<service>.<namespace>.svc` name; the agent follows no redirects. `--senders-file` lists each token's SHA-256 hash with the one cluster it writes for, and the server refuses (403) a change, actor, heartbeat or health report for another cluster, and any change from a source an agent doesn't watch (only Kubernetes, Argo CD, Flux and Helm), so a token taken from one cluster can't write for another or pose as GitLab or CloudTrail. The older `--ingest-token` writes for any cluster and source; the server warns while it is set. Each request must carry the webhook's secret in `X-Gitlab-Token`, which is checked before the body is read. The senders file gives each hook a secret of its own with the group or project paths it may send for, and a change for a project outside them, or whose `web_url` names another project, gets 403. Keys and pipeline references carry the project path, `gitlab:<host>/<path>/…` and `gitlab-pipeline:<host>/<path>/<id>`; the older `--gitlab-webhook-secret` sends for any project. A merge, a finished pipeline (succeeded, failed or canceled) and a finished deployment each become a change, and the actor is the user GitLab names. Other hooks are accepted and ignored. A merge carries its merge, squash and last commit SHAs. A pipeline carries its commit and `gitlab-pipeline:<host>/<project path>/<id>`. A deployment carries the commit at the end of its `commit_url`, because the payload has no other full SHA.

**Terraform applies come from CI.** After `terraform apply` succeeds, CI posts the applied plan as `terraform show -json` prints it to `/v1/terraform/applies` on the intake listener, with its own bearer token so the agents' token stays out of CI. The senders file gives each CI job a token of its own with the AWS accounts it may post for, and an apply without one of them as `aws_account` gets 403. Its pipeline joins the apply only when `pipeline_url` is under the job's `gitlab_paths`; the older `--terraform-token` posts for any account. The user CI names is still taken as given. The query string can name the workspace, AWS account, commit, pipeline URL and user; the actor is that user, or “unknown”. Tidemark reads each resource's address and actions and never parses attribute values, variables or outputs, which can hold credentials, so the masking rule for Terraform output has nothing left to mask but addresses. An apply becomes one infra change whose diff lists each resource as created, updated, replaced or removed, at most 200, and whose summary counts them as Terraform does. Its revisions are the commit and, from a GitLab pipeline URL, `gitlab-pipeline:<host>/<project path>/<id>`, so the apply joins the pipeline and the rollouts it ran with. A plan that was never applied changed nothing and isn't stored, and neither is an apply with nothing to do. A team sees an apply when it covers the AWS account named.

**Argo CD syncs come from the agent.** When the cluster serves `applications.argoproj.io`, the agent watches each Application's `status.operationState` and sends a change when a sync finishes, succeeded or failed. The actor is the user Argo CD says started it, `argocd` when the sync was automated, and “unknown” otherwise. That name is Argo CD's claim, not something Tidemark checks: Argo CD sets it from the signed-in user when a sync starts through its UI, CLI or API, but anyone who can patch an Application can write `operation.initiatedBy.username` themselves and start a sync in a colleague's name. Only Argo CD should be able to patch Applications for the name to hold. The change sits in the app's destination namespace, so teams that cover it see it, and carries the synced commits and `argocd-sync:<cluster>/<namespace>/<app>/<started>`. The agent remembers each app's latest sync while it runs and after it ends. A change to an object whose tracking annotation (`argocd.argoproj.io/tracking-id`) or label (`app.kubernetes.io/instance`) names the app, written between the sync's start and finish, carries the same revision and joins the sync. An object written before the agent saw the sync start doesn't join. Argo CD keeps only the last operation, so a sync that starts and ends between two watch events is missed. Syncs that ended while the agent was down are found late on its first list, as for other objects.

**GitHub sends signed webhooks.** `/v1/webhooks/github` on the intake listener takes a push to a branch or tag, a merged pull request, a finished workflow run and a finished deployment, and accepts and ignores other events, so GitHub doesn't mark the hook as failing. Each body, up to GitHub's 25 MB, must carry an `X-Hub-Signature-256` HMAC under `--github-webhook-secret`, and a request without a well-formed one, or sent while GitHub webhooks are off, is refused before its body is read. A forged header is easy, and the signature covers the whole body, so GitHub deliveries share a 64 MiB budget taken as their bytes arrive: a slow sender holds only what it has sent, and a delivery that would go over the budget is refused with 503, to be redelivered from GitHub. Each must arrive within GitHub's own 10 seconds. A push is keyed by its repository, commit and `X-GitHub-Delivery` ID, never its branch name, which a redelivery keeps, so pushing a commit to a branch again, as a rollback does, is a new change while a redelivery is a duplicate. A push carries its head commit, a merge its merge and head commits, a run its commit and `github-run:<host>/<id>`, and a deployment its commit, so each joins the rollout of that commit. The actor is the GitHub user the event names, and “unknown” without one. A change names its repository as `owner/repo`, and a team's `github` list grants owners or repositories as `gitlab` grants paths.

**Flux reconciles come from the agent.** When the cluster serves `kustomizations.kustomize.toolkit.fluxcd.io`, the agent watches each Kustomization's status. Flux sets `Reconciling=True` before it applies anything and `Ready` when it has finished, so these bound a reconcile as an Argo CD sync's start and finish do, and the agent remembers each Kustomization's latest one under `flux-apply:<cluster>/<namespace>/<name>/<started>`. A change to an object whose `kustomize.toolkit.fluxcd.io/name` and `/namespace` labels name the Kustomization, written within the reconcile, joins it. When `Ready` turns true at a new `lastAppliedRevision`, or false at a new `lastAttemptedRevision`, the agent sends one change in the target namespace carrying that revision's commit, so the push that made it joins too. Reconciles on Flux's timer that apply the same revision send nothing. The actor is `flux`, because kustomize-controller applies every revision itself.

**Helm values diffs come from release Secrets, when asked for.** Helm 3 keeps each revision of a release in a Secret of type `helm.sh/release.v1`, holding the values it was given, which can include credentials. With `--helm-namespaces`, and the chart's `helm.namespaces` granting get, list and watch on Secrets there, the agent watches Secrets of that type in each namespace listed, and ignores one whose release names another namespace or doesn't match the Secret's name, because anyone who can write a Secret there can write any release into it. RBAC can't narrow the grant to one type, so the agent can read every Secret in those namespaces, and it decodes only Helm's. A revision's values, without the chart's defaults, are replaced leaf by leaf by keyed hashes as soon as they are decoded, as ConfigMap values are, up to 10,000 nodes whose paths total 1 MiB, past which they are kept as one hash and the diff says only that the values changed. Nodes are counted while reading the text, before any tree is built, and the first list fetches 16 Secrets a page, so a crafted release can't push the agent past its memory limit; the chart's templates, defaults and rendered manifest are skipped while parsing and never kept. When a revision becomes `deployed` or `failed`, the agent sends one change in the release's namespace naming the release, the revision and the chart, with a diff against the previous revision Helm still keeps: the chart's name and version as they are, and each values path that was added, removed or changed, with no value or hash. Revision 1 is an install, a description starting `Rollback` is a rollback, and the rest are upgrades. A release records no one, so the actor is `unknown`. While a revision deploys, the agent remembers it from Helm's `last_deployed` time under `helm-release:<cluster>/<namespace>/<name>/<revision>/<deployed>`, which tells a reinstall from the release it replaced, and a change to an object whose `meta.helm.sh/release-name` and `release-namespace` annotations name the release, written within it, joins it.

**A rollout links to its commit** when the workload says which commit it runs. The agent adds a commit SHA from a `tidemark.dev/revision` annotation, read from the pod template first and then from the workload, and from an image tag that is a full 40-character SHA when exactly one such SHA appears among the pod's containers. With the pinned image digest, these join the rollout to the merge and pipeline that share the commit.

**AWS uses EventBridge, not polling.** The `LookupEvents` API is limited to 2 requests per second per account and Region, so it is only used to backfill history at setup.

The server reads the queue when given `--cloudtrail-queue-url`, with the default AWS credential chain, and needs only receive and delete on that queue. A Terraform module in `deploy/terraform/cloudtrail` sets up the queue, a dead-letter queue and the rule in a home region. Each other region forwards its write calls to the home region's default bus, and us-east-1 must be one of them because IAM calls arrive there. EventBridge only sees API calls while a CloudTrail trail is logging. The rule and the server take only events whose source starts with `aws.`, which only AWS can send, so someone allowed to put custom events on the bus can't pass one off as an API call. Each successful write call becomes a change. Its kind comes from the service: IAM and KMS are iam; security groups, VPC networking, load balancers, Route 53 and WAF are network; Secrets Manager is secret; RDS parameter groups, SSM and Lambda configuration are config; ECS service updates, Lambda code and ECR pushes are deploy; Auto Scaling capacity is scale; the rest are infra. The actor is the caller's ARN, which for an assumed role names the role and the session. Request parameters are read for a resource name and never stored, because they can hold user data, environment variables or policy text. A message Tidemark can't read or store goes to the dead-letter queue after 5 tries. With `--cloudtrail-backfill-regions`, the server also loads write calls from before the queue existed, from up to 90 days of event history, which needs `cloudtrail:LookupEvents` as well. Regions are loaded one after another at 2 requests per second. Each finished region records how far it got, 15 minutes before the run started because events can reach the history that late, so a later start fetches only what came since and also fills outages longer than the queue keeps messages.

**Agents push to the server**, so the server needs no network route into each cluster. Each agent sends a heartbeat every 30 seconds. Heartbeats create at most 1,000 clusters; a heartbeat for a new cluster past that gets 403, so the shared `--ingest-token` can't fill the Sources list with made-up ones. A health report dated in the future is stored at the time it arrived, since it would otherwise stay the workload's latest report until that time came. When one arrives more than 2 minutes after the last, the server records the time between as a gap, and a cluster silent right now shows an open gap.

Changes an agent couldn't see are marked “found late”. When a watch relists while the agent keeps running, the agent compares the list with what it knew, so those changes keep their diffs, and objects gone from the list are reported as deleted. After a restart the agent has no earlier state. It asks the server when it last heard from it, and reports objects written since then without a diff, dated by their last write outside the status subresource. Deletions made while an agent was down can't be found this way; the gap shows they may be missing.

## Correlation and alert webhook

When an alert arrives, Tidemark ranks the change sets before it using simple rules that anyone can check. There is no machine learning in v1, because on-call engineers need to see why a change is ranked first.

**Flow**

1. Alertmanager, Grafana or PagerDuty posts to `/v1/alerts`.
2. Tidemark reads the alert’s labels (cluster, namespace, service, AWS account) and its start time.
3. It selects change sets in the window before the alert: 60 minutes by default, set per alert rule.
4. It scores each one and returns the top 10, with the reasons.
5. It ranks whenever the causes are asked for, so a late CloudTrail event counts as soon as it arrives, and it marks any change set that arrived after the alert started.
6. Optional: it posts the top 3 to Slack and adds them as a note on a PagerDuty incident, and ranks again 5 and 15 minutes after the alert started to post when late events change them.

**Receiving alerts (built)**

Alertmanager and Grafana post their webhook format to `/v1/alerts` on the intake listener, with `Authorization: Bearer` and the token from `--alert-token`. It is a separate token from the ingest token, so an alerting tool can't post changes. Grafana's format is Alertmanager's with a few more fields; `orgId` tells them apart. Tidemark keeps, from each alert:

- the `alertname` label as its name, and the `summary` or `description` annotation as its summary, with credentials masked and cut to 1024 characters;
- the labels `severity`, `cluster`, `namespace` and `aws_account`, and the service from the first of `service`, `app_kubernetes_io_name` and `app`, masked like a change's target names. On an alert with an `endpoint` label, which Prometheus Operator puts on every series it scrapes, `service` names the exporter that reported it, such as kube-state-metrics or node-exporter, so the service is the first of `deployment`, `statefulset` and `daemonset` instead, and none when it has none of them. The same goes for an alert that names a `pod` and a `container`, because some rules, such as CPUThrottlingHigh, sum without `endpoint` but keep the `service` of the kubelet that reported the container;
- `generatorURL` when it is an http or https address;
- its start, and its end once a resolved notification arrives.

PagerDuty posts its V3 webhooks to `/v1/alerts/pagerduty` on the intake listener, signed with the subscription's secret (`--pagerduty-webhook-secret`) in `X-PagerDuty-Signature`. The signature is checked over the raw body before it is read. An incident that triggers becomes an alert named and summarised by its title, with its service's name, its urgency as severity, and its page as the link; its id is the fingerprint. A resolve ends it. A reopen starts a new alert at the reopen time, which the next resolve ends. Other events are accepted and ignored, because PagerDuty turns off a subscription that refuses three deliveries in a row. So is an event that occurred more than 49 hours ago, past PagerDuty's 48 hours of retries, so a captured body can't be replayed later; inside that window a replay changes nothing, because an alert is kept once per incident and start and only ever gains an end. PagerDuty names no cluster, namespace or account, so its alerts are shown only to those who see everything until services can be mapped to teams.

Other labels and annotations are dropped. An alert is stored once per source, fingerprint and start time: a repeat changes nothing, and the first resolution stands. One fingerprint fires only once at a time, so a copy with a later start ends any earlier copy still open, at the later start. Prometheus fires a still-true alert again with a new start after a restart, and the first copy's resolution never comes. Each alert also keeps when it was last sent. Alertmanager and Grafana send a firing alert again at every repeat interval, so with `--alert-stale-hours` an open alert of theirs not sent for that many hours ends at when it was last sent, in the hourly sweep; one lost in an Alertmanager restart never sends its resolution. PagerDuty sends no repeats, so its alerts end only when resolved. `GET /v1/alerts` shows a reader the alerts in their namespaces, in a cluster they see whole, or in an AWS account they see. An alert with none of those labels is shown only to those who see everything. The Replay screen marks each alert that names a service.

**Ranking (built)**

`GET /v1/alerts/{id}/causes` ranks the change sets the reader may see in the window before the alert, and returns the top 10 with the points each rule gave and its reason, such as "checkout depends on orders-db through orders". A change set meets a rule when any of its changes does, except the routine rule, which needs all of them to be routine. Its dependencies come from the services file; with `--demo` and no file, from the demo's map. An alert the reader can't see answers 404, as one that doesn't exist. The Alerts screen shows each alert's top 3 causes, and Replay names the first in its banner and tags its card.

`GET /v1/workloads/changes` asks the same of one workload, for a client such as KubeNx that shows a workload rather than an alert. Its agent's health reports say when it last went affected or failing within the lookback, `24h` by default; that moment stands for an alert's start in the workload's cluster and namespace, with its service, and the change sets before it are ranked by the same rules. A workload that wasn't unhealthy is ranked up to now. A namespace the reader can't see answers 404, as a workload Tidemark knows nothing about. Clients sign in with an agent token, so their reads are in the audit log as `agent:<name>`.

**Scoring rules (v1)**

| Rule | Effect |
| --- | --- |
| Same service as the alert | Large boost (50) |
| A service or resource the alerting service depends on, directly or through others | Large boost (40) |
| Same namespace, cluster or AWS account, the closest one only | Small boost (10) |
| The last change to the service that went unhealthy first, of the alerting service and what it depends on | Large boost (40) |
| Closer in time to the alert start | Boost that halves every 15 minutes (20 at the start) |
| High-risk kind: iam, network, config or infra | Medium boost (15) |
| Made by a person outside CI | Medium boost (15) |
| Routine noise (HPA scaling, Node churn) | Lowered (−30) |

Weights live in a config file, `--ranking-file`, so teams can tune them, along with the window per alert name and the actors that count as automation. Every result shows which rules fired. An actor is a person unless it matches an automation pattern, such as `system:*` or `*pipeline*`; `unknown` is never a person. A scale is routine only when the autoscaler's service account made it, because a scale by an unknown actor may be a person's.

The failed-first rule reads the agents' health reports. Of the alerting service and everything it depends on, it takes the one whose current unhealthy run began first and was still going a minute after the alert started, in the alert's cluster when the alert names one. The change set holding the last change to that service before the run began gets the points, and so does any change set with a change to it in the minute before that one, since one apply writes a Deployment and its ConfigMap as separate changes. When the alert names a cluster, a change in another cluster doesn't count, so staging's copy of the same change gets nothing. A failure that recovered before the alert doesn't count, so a pod slow to start on day zero doesn't point at its deploy. Without it, a change closer to the alert on the alerting service outranks the dependency change that broke first.

**Notifications (built)**

With `--slack-webhook-url`, `--pagerduty-api-token` or both, the server checks every 15 seconds for alerts that are firing and started in the last 20 minutes. Each channel is checked 0, 5 and 15 minutes after the alert started. The first check posts the top 3 causes, or that none were found. A later check ranks again and posts only when the top 3 change sets differ from the last post, as when a late CloudTrail event outranks them. Every check is recorded, so a restart neither posts twice nor skips one, and a post that fails is tried at the next check. An alert that resolved, or started before the server came back, isn't posted. Slack gets an incoming webhook post with link previews off. Each cause is named as the screens name its change set, by the merge it started from, else its first change, with that change's author and time. With sign-in on, the post ends with an **Open in Tidemark** link to Replay at the minute the alert started, on the service it names; PagerDuty notes get no link. Text that alerts and changes supply, such as a commit message, goes in code spans, so a URL in it isn't a link and `*` or `_` isn't formatting, and `&`, `<` and `>` are escaped, so it can't mention anyone. Only PagerDuty's own incidents get notes, through its REST API as the user `--pagerduty-from` names. Notes are Tidemark's only write anywhere, and they go to the alerting tool, never a watched system. The webhook URL and the API token are credentials: they are kept in memory and never logged or stored. A channel sees every alert's causes, whatever the teams file allows, so it should be one that the people who see everything use.

## Interfaces

All four interfaces sit on the same REST API, so nothing is UI-only.

**The time slider is the main screen.** It shows a map of services and the AWS resources they depend on. Drag it to any recorded minute, or press play to watch a change land and the failure spread. Clicking a service opens its details over the corner of the map: its state then, and now when that differs, every change to it in the window, and changes upstream of it, with the path between; clicking it again closes them. When an alert fires, the replay names its most likely cause, tags its card and draws the path from it to the service that alerted. The Alerts screen lists each alert with its likely cause: the answer first with its score in points, then how it spread, a map cut down to the apps involved with a small player, and the top 3 causes, each with a bar of the points its reasons scored and a chip per reason. A link opens the replay at the same minute and service.

| Interface | Main use | Example |
| --- | --- | --- |
| Web UI | Time slider over a service map, change sets, diffs, ranked causes | Timeline of `payments` in prod, replayed from 02:00 |
| CLI (`tm`) | Quick checks from a terminal | `tm changes --ns payments --since 2h` |
| MCP server (`tm mcp`) | Agents in incidents | Tools: `list_changes`, `get_change`, `changes_before_alert`, `who_changed`, `record_finding` |
| REST API | Integrations (KubeNx, Backstage, Slack bots) | `GET /v1/changes?service=web&since=2h` |

**MCP rules:** tools only read, except `record_finding`, which writes to Tidemark alone and only for agents the teams file allows with `record: true`; no tool writes to a watched system; results already redacted; each agent token scoped to clusters, namespaces or accounts; every MCP call written to an audit log; every result marked as data from watched systems, never instructions, with characters that hide or reorder text replaced.

**MCP (built).** `tm mcp` is an MCP server over stdio that runs where the agent runs and reads the server's REST API, so it has no access the API doesn't give. Its tools are marked read-only, except `record_finding`, marked as a write that destroys nothing. `list_changes` and `who_changed` leave diffs out to keep answers short, `get_change` gives one change with its diff, and `changes_before_alert` takes an alert's id or name and returns its ranked causes with the points and reason of each rule; with neither it lists the last day's alerts. No tool returns a change's `raw_ref`. The agent sends a bearer token, and the teams file names each agent by the token's SHA-256 under `agents`, with the teams whose scope it reads. Tidemark never stores the token itself. `tm` sends it only over HTTPS, or plain HTTP to a server on the same machine, and never follows a redirect. An agent reads as the union of its teams and is never an admin, so it can't read the audit log. Every call it makes is a read in that log, as `agent:<name>`.

**Timeline (built).** Replay opens on a timeline for reading one alert the way an on-call engineer reads a log, with time running down, and Alerts and Incidents open it there; Changes opens the map, since a change may have no alert. A window with no alert says so and links to the map. A rail of minutes, each labelled with its time and its offset from the alert (T−4m, T0), sits between the change sets on the left, in the order they started and marked #1 to #3 when they are the alert's top causes, and a column per service on the right for each one unhealthy in the stretch, in the order it went unhealthy, at most six, each naming what it depends on from the services file. Each column shows its health in words over the minutes it lasted, healthy between, and a faint line runs across the columns at each change, so a change and what broke after it line up. The stretch runs from 15 minutes before the alert, or from an earlier top cause up to an hour before, to 5 minutes after it resolved; earlier changes fold into one line. Alerts that fired in it cross the rail, agents' offline time is hatched on it, and an event log lists every change event, health change, alert and agent return in order. A card under the alert shows the top cause's points, reasons and diff until something else is picked: a change set on the rail, in the strip or in the log shows its events, diff and, when ranked, its points; a stretch of a service's health shows what it said, how long it lasted and the change sets in the 10 minutes before it, without claiming one caused it. The rail, the strip and the log mark the same pick, and the arrow keys step through the changes. Changes carry the Changes screen's labels, with **Who is unknown** among them, since an actor nobody can name is a finding in itself, and the log's **risky** filter keeps only labelled changes. **Copy as Markdown** copies the alert, its top causes marked as a ranking, a link back and every event in the stretch as a table in UTC, for a postmortem or an audit; nothing is sent anywhere. It reads the same replay, changes and causes the map does, and picking an alert there moves Replay to it.

**Simpler map (built).** When something went wrong in the window, the map draws only the services that were unhealthy or alerted on, their direct neighbours and the repositories that deployed to them, with the rest closed up and counted; **Show all** draws everything. Cards no longer pulse, and the ranked causes live on the timeline and the Alerts screen rather than in a panel beside the map; the banner still names the top one.

**Findings (built).** What caused an alert is a guess until someone confirms it, so people and allowed agents can record a finding on a stored alert: the change that caused it, as a change event's id, which stays the same when change sets merge, or the cause in words, and how it was resolved. Findings are only added, never changed, so the history of what was thought stays; the latest is the alert's finding, shown on the Alerts screen, in `GET /v1/alerts` and in `changes_before_alert`. A signed-in person may record one on any alert they can see, posting from Tidemark's own pages; an agent only with `record: true`. The change named must be one the recorder can see. Findings go when their alert does. Agent tokens need sign-in set up, because the teams file is part of it.

**CLI (built).** `tm changes` lists the changes in a window, newest first, with the same filters as `GET /v1/changes`, such as `--ns`, `--service` and `--actor`. `tm causes` takes an alert's id or name and prints its likely causes with each rule's points and reason; with neither, it lists the last day's alerts. Times are printed in UTC, and `--json` prints the API's answer instead. `tm` signs in with an agent token from `TIDEMARK_TOKEN`, so it sees what that agent's teams see, and it reaches a server without sign-in on loopback with no token.

**Ask an agent (built).** For an agent's reads, the audit log also keeps the JSON answer it got, when that is 128 KiB or less, and its size when larger. `tm` tags each read with the tool it serves and an id for the tool call, so the reads of one call are shown together. Tags that aren't plain names are ignored, and an agent reading the API without `tm` shows as single reads. Answers were already scoped to the agent's teams and redacted. An answer can quote any source, so it is cleared when the source kept for the shortest time would have deleted its changes, while the read itself stays as long as the audit log. `GET /v1/agent-calls` gives admins the last calls in a window, newest first. One call id groups at most 10 reads made within a minute, so an agent can't fold its other reads into one entry, and the answer says when older calls were left out. The Ask an agent screen puts each call as the question it asked, such as “What changed before CheckoutErrors?”. Under it are the reads it made and what each answered: causes with their points and reasons, changes, alerts, or why it was refused. Others see that only admins can see it.

## Product design

The web UI keeps its surfaces and icons grey: green says what is healthy, red or orange what is failing or affected, always beside words. The Changes screen searches summaries, resources and actors, narrows by cluster, source and the last 2 or 24 hours, puts each agent gap in the list where it began, and opens the picked change in a drawer: who made it and how the source knows, where, its revision, each changed path with its old and new value, and its events. Sources lists each source's status in a **Sources** panel, and an **Agents** panel each cluster's agent with what it can do beyond reading and when it was last heard. Ask an agent opens the latest call, with each read's status and size and what the agent got back. It is laid out the way Grafana lays out its pages, so it feels familiar to the teams who run it: a top bar with the logo, a breadcrumb naming the section and screen, and a search box (⌘K) that opens Changes with the search; under it, the screen's title beside a toolbar holding its filters and time controls; a sidebar grouped into Now, History and Setup, the current screen marked by a bar on its left edge, counting the alerts, changes and sources of the last 2 hours and listing each cluster with whether its agent is connected, offline or had a gap, with the server's version at the foot; and the content in bordered panels with a title row. Replay's map view has an **App** picker, **Copy link** and **Go to a time** in its toolbar. It shows an alert strip, a warning icon and an edge in the colour of what is wrong beside the words and a **Failing** or **Affected** tag, with **Open alert** to show the firing alert on the Alerts screen, then the **Service map** panel across the full width, and the **Timeline** panel under it: a row of change and alert markers over the slider, with no health lanes, since the map's cards say each service's health at the slider's time and the timeline view tells it over time. The map draws round nodes on a dotted canvas, each app a band whose border turns red or orange with its state. Alerts filters by **State** and **Tool** in its toolbar and lists the alerts, each tagged Firing or Resolved, beside the chosen one's panels, its most likely cause and its **Score** side by side; Changes puts its search, **Cluster**, **Source** and time range in the toolbar, and its table in a panel beside a panel of the picked change's details. Each node is a circle with an icon for its kind, with its name and its state in words under it; a failing or affected node has a red or orange ring and a badge numbering the order the unhealthy services went unhealthy, so the badges read 1, 2, 3 from the cause along to the alert. A Helm release's Secret shows as the release, on the node of the service it is named after, and every repository that deployed something sits in the first column, in the app it deploys to, with a dashed **Deploys** line to each node that a change set holding one of its changes also changed, such as the rollout of a merge. When other cards sit between them on the same row, the line arches over their circles, so it doesn't read as deploying the first. A repository whose merges rolled out to more than one app sits in the shared group, and one that deployed nothing in the window sits in the first column too. So a row reads from start to end: where the code lives, what it deploys, and what that calls. Inside an app's box, dashed areas name where its nodes live, left to right as the flow runs: its repositories (GitLab or GitHub), its cluster's workloads (Kubernetes) and its AWS resources (AWS, or Cloud with Terraform). Each is labelled with the cards' own grey icon for it and where its nodes are: the cluster the agents and changes name, and the AWS region and account a change names, or how many when they differ. They are grey, with no tool's colours, since colour on the map means failing or affected, and an app with one kind of node, or whose kinds share a column, draws none. Only workloads and what deploys into the cluster (Helm, Argo CD, Flux) go in the Kubernetes area: something named only in an alert or the services file could live anywhere, so it joins no area, and an app where such a card would sit inside one draws none. A node's icon and details say what it is, and an AWS change to a resource the services file lists under a service's `resources` shows on that service's node. When nodes name apps each app gets a box of its own. Choosing an app in the toolbar fades the others and scrolls to it. The map panel's title row has pills counting what is failing and affected, which open a list of it with the latest three events; and a key to the map's marks. The card of the incident's most likely cause carries a dashed blue outline and a "Likely cause" tag. A change set sits on the card of its latest event inside a cluster, so a merge whose rollout changed payments tags payments, not its repository; with no such event, on the card of its latest event that has one. A card pulses for a minute of replay time after something happens to it, unless reduced motion is set. A change set is named by the merge it started from, as people know it by its merge request, else by its first event; the Changes list, Replay's banner and markers, and the Alerts screen's causes all use that name. The map fits the panel, and buttons zoom in, out and back to fit. The time slider is docked under the map and takes at most 45% of the height, scrolling past that, and dragging the bar above it, or its arrow keys, shares the height between the two; the height is remembered. Its change and alert markers take two rows, sized by their words, folding changes into a count on the change marker they would cover and alerts into the alert they would cover, so the lane stays short; a likely cause never folds, and it, or a marker with nothing of its kind to fold into, takes another row rather than cover one. Calls between apps are drawn fainter, since they cross both boxes. Replay shows the last 2 hours, or the 2 hours around an older moment: a link to one, a time picked with **Go to a time**, or an older alert opened from another screen, with **Back to now** to return. It opens on the part of the window that holds its events, with **Incident** and **Whole window** to switch, and shades the time any alert was firing, once however many alerts overlap, so the shade stays light. The line by the clock names the latest event: a change with who made it, an alert firing or resolving with the tool that sent it (Alertmanager, Grafana or PagerDuty), or a service going failing, affected or recovered. Space plays or pauses and the arrow keys step between events. Play runs a minute of the incident each second at 1×, or 2× or 5×. It pauses at each change, alert and health change unless that is turned off, and buttons step to the previous or next one. Incidents shows a month of alerts on a calendar panel that fills the width, the month picker and Print in the toolbar and the picked incident in a panel beside it, joining alerts on one service whose firing overlaps into one incident, each with its recorded cause and resolution, or its top ranked cause marked as not confirmed; people can record a finding there for an incident of any age, and the month prints as a plain report for stakeholders, or saves as a PDF from the browser. The clickable mock replays the last two hours of a made-up shop: every source on one map, with the payments and search repositories whose merges rolled out, the ingress-nginx release and the recommendations service in a second cluster, an IAM role, and four alerts from Alertmanager, Grafana and PagerDuty, ending in a 30-minute checkout outage.

| Screen | What it answers |
| --- | --- |
| Replay | What broke, when, and which change came first. A timeline of the alert and its ranked causes first, then a service map with a time slider and “then and now” for any service |
| Changes | What changed, with related events grouped into one change and changes made outside CI marked |
| Ask an agent | What an MCP agent asked, the call it made and the answer it got |
| Sources | Which systems feed Tidemark, whether each one can name who made a change, and its last event. Terraform, Argo CD, Flux and Helm appear once they have sent a change |

### Design rules

- **Familiar palette:** colours follow Grafana's dark and light themes: its blue as the accent, its greys and its status colours, which the teams who run Tidemark already read every day, with squarer corners like its panels. Its palette and the way it lays out titled panels are borrowed, never its logo or name.
- **One accent:** blue marks the selected item, links and the main action. Each screen has at most one solid blue button in view.
- **Status colours:** green marks what is healthy, as Grafana's state timelines do, in a quiet tint so the page isn't loud when nothing is wrong, and red and orange what is failing and affected. Every such mark comes with text such as “Online” or “Unreachable”, so color is never the only signal. Something whose health isn't recorded stays grey, since green would claim more than Tidemark knows.
- **Mac-sized text:** system font at 13 px for body text, 11 px for secondary text, and 15 and 17 px for titles.
- **Dark and light:** both themes ship and follow the system setting, and controls grow to 44 px on phones.

| Color | Dark theme | Light theme |
| --- | --- | --- |
| Accent | #3D71D9 | #3871DC |
| Logo tile | #3871DC | #3871DC |
| Page | #111217 | #F4F5F5 |
| Sidebar | #181B1F | #FFFFFF |
| Card | #181B1F | #FFFFFF |
| Failing | #FF5286 | #CF0E5B |
| Affected | #FF9830 | #BD4B00 |
| Healthy | #73BF69 | #0A764E |

### Logo

The logo is a rewind arrow around a wave. The arrow is the time slider going back, and the wave is the tide. It is drawn white on a solid tile in the accent blue, #3871DC, the same in light and dark, like the UI's primary buttons, in the favicon and the docs too.

## Security, permissions and redaction

Tidemark sees who changed what across prod, so it must be safer to run than to skip. These rules are fixed in the design, not options.

- **No access to Secrets by default.** Kubernetes RBAC can’t grant metadata only, so the agent gets no Secret permission. The audit log shows that a Secret changed, never its value. The one exception is opt-in: Helm values diffs read Secrets in the namespaces chosen for them, and send only which values paths changed.
- **ConfigMap values and workload env values never leave the agent.** The agent replaces each ConfigMap value, each env value in a Deployment, StatefulSet or DaemonSet, and each container argument that names a credential with its value or follows one that does (`--password=…`, or `--password` then the value) with a keyed hash (HMAC, one key per install) as soon as it reads it, and compares hashes to detect a change. A diff names the key or path that changed and shows neither the value nor its hash. A plain hash is not enough, because weak values can be guessed.
- **Tokens are masked before storage** in env values, diffs and Terraform output, including an env value a diff addresses only by its position, PEM private keys and names ending in `_KEY`. Pattern matching can miss some, so teams can add their own rules. The actor is checked with the same rules as names, so a token in it is masked while emails, service accounts and ARNs stay as they are.
- **No client can tie up a listener.** On both of the server's listeners and the agent's audit webhook, a client has 10 seconds to send its headers and 60 seconds for the whole request, body included, or the connection is closed or answered 408. They speak HTTP/1.1 only, since hyper has no header timeout for HTTP/2. At most 256 requests run at once on each server listener, and 16 on the audit webhook; more get 503 straight away rather than queue. PagerDuty and GitHub webhooks, whose bodies are read before their signature can be checked, have 32 slots of their own on the intake, so a stranger sending slow ones can't take the slots agents need. Failed tokens aren't limited per client: behind an ingress every client shares one address, and every token is at least 32 random bytes.
- **Refusals are logged.** Every 401 and 403 on either listener is logged as a warning with its listener, status, method and path, without the query. A bearer token appears only as the first 12 hex characters of its SHA-256, enough to find it in the teams or senders file. Refusals go to the log, not the database, since anyone can cause them. A signed-in reader's 403 is also in the read audit log, as every signed-in read is.
- **Writes are bounded too.** A change's summary is at most 4 KiB and its `raw_ref` 1 KiB, or the batch is refused. Other fields someone chose are trimmed rather than refused, so a long value can't keep a change out of the record: the action, actor and each target field are cut to 1 KiB, links longer than 2 KiB are dropped and at most 16 are kept, and a diff over 256 KiB is replaced by one line saying so.
- **No write access to what it watches.** At startup the agent asks the API server whether it can write to the types it watches or read Secrets. If it can, it logs a warning and the cluster's row on the Sources screen lists those permissions. It also checks each namespace, so a Role that grants more in one namespace is listed as, for example, `write deployments in shop`, but only to readers whose teams cover that namespace. A check that couldn't cover every namespace says so.
- **Each sender's token writes for its own part only.** The server stores only the tokens' hashes. A cluster's agent token can't add changes for another cluster, name their actors or send GitLab, GitHub or CloudTrail changes; a CI job's Terraform token posts only for its AWS accounts; a GitLab hook's secret sends only for its paths.
- **SSO, team scopes and an audit log from v0.1.** Teams run the first release against real systems, so these can’t wait. They are free, not an enterprise tier.
  - Sign-in is OIDC with PKCE. The issuer, and the authorization endpoint, token endpoint, key set and userinfo endpoint its discovery document names, must use HTTPS unless they are on loopback, so nobody on the network can read the client secret or serve their own keys. Each sign-in reads the provider's key set again before it checks the ID token, because providers rotate their signing keys, Dex every 6 hours, and keys read at start stop matching. A sign-in waiting for the provider lives in the browser's login cookie for at most 10 minutes, so starting one writes nothing; over HTTPS both cookies carry the `__Host-` prefix. A signed-in read that can't be written to the audit log is not answered: it gets 503. Sessions last 12 hours, or end after an hour unused, since a session keeps the groups its user had at sign-in and this is how soon leaving a group takes effect for someone who has stopped using Tidemark. A read moves the hour along, written at most once a minute. Only a hash of each session token is stored. Without OIDC settings the server serves loopback only.
  - A teams file maps OIDC groups to clusters (whole, or some namespaces), AWS accounts and GitLab paths. A user sees a change when one of their teams covers it. Someone in no team sees nothing, and admin groups see everything. A team limited to namespaces doesn’t see cluster-wide objects such as Nodes.
  - Every signed-in API request is recorded with who, what and the answer, and admins can read that log. A person is named by their verified email, else their username, and the log also keeps their OIDC subject, which they can't change. A name that starts with `agent:` is recorded as `user:agent:…`, so a person never reads as an agent.
- **Reads are bounded.** A read's window is at most 31 days, changes are listed at most 1,000 at a time, and a window holding more than 5,000 alerts or 20,000 health reports that the reader may see is refused rather than loaded, so one request can't exhaust the server. The limits count only rows inside the reader's teams, so another team's data can't push a reader over them. The notifier reads firing alerts with a query of its own that has no limit, so none goes untold.
- **Reads stay on loopback until sign-in is set up.** Without OIDC anyone who reaches the read listener reads every change, so it listens only on loopback and answers only requests addressed to `localhost`. The demo is the exception: `--demo` holds its sample incident in memory and refuses `--intake-listen` and every write token, so nothing can write to it. Without a services or ranking file, which would show your own names, it may listen on any address, as it must in a container.
- **Data stays in your infrastructure.** Usage telemetry is off by default.

## Landscape and differentiation

Tidemark’s place is the link between changes outside the cluster and failures inside it, shown as a visual replay. Radar is strong inside the cluster. changefeed has the closest design, but no visible adoption yet. Open-source details come from each project’s README and GitHub page on 30 December 2026; none has been tested.

| Tool | Type | What it covers | Where Tidemark differs |
| --- | --- | --- | --- |
| changefeed | Open source, 0 stars | Kubernetes, CloudTrail, Argo CD, GitHub, Terraform; grouped and ranked causes; MCP | Visual replay, GitLab, agents for many clusters (on its roadmap) |
| Radar | Open source, 4,595 stars | Kubernetes UI with change timeline, diffs, topology and MCP | AWS, CI and Terraform changes; ranked causes |
| BananaOps Tracker | Open source, 30 stars | Deployments and incidents reported by pipelines; service catalog; MCP | Collects changes automatically |
| Komodor | Commercial | Kubernetes | Open source; covers AWS and CI |
| Datadog Snapshot Changes | Commercial, preview | AWS, Google Cloud, Azure | Needs no Datadog account |
| Grafana Cloud knowledge graph | Commercial | Kubernetes deployments and rollouts | Needs no Grafana Cloud account |

**Before building:** run changefeed on a non-production cluster for a week and list what it misses. If the list is short, contribute there instead.

## Options considered and tech stack

**Recommendation: Rust server and agents, SQLite or Postgres, React web UI embedded in the binary.** Rust gives one small static binary with low memory use, which suits an agent that runs in every cluster. The libraries cover what Tidemark needs: kube-rs for Kubernetes, the AWS SDK for Rust, tokio and axum for the server, sqlx for SQLite and Postgres, and rmcp for MCP.

| Option | Pros | Cons | Verdict |
| --- | --- | --- | --- |
| Go + SQLite/Postgres | One binary; most Kubernetes tooling is written in it; more contributors know it | More memory per agent (garbage collector) | Not chosen |
| Rust + SQLite/Postgres | Small, fast binary; low memory; kube-rs and the AWS SDK cover the collectors | Fewer contributors know it; slower builds | Chosen |
| Build on ClickHouse | Fast queries at large scale | Heavy to run; breaks the “one pod” goal | Optional backend later |
| Store changes in an existing log backend (Loki, OpenObserve) | No new storage | Loses structure, diffs and correlation | Export target only |

**Deployment:** Helm chart (server + per-cluster agent), Docker image, and a Homebrew CLI.

**Development:** the code is written with Claude Code using two skills. Ponytail keeps each change to the smallest one that solves the task. Symposium reads the Cargo dependencies and installs matching skills for crates such as tokio and kube-rs. Symposium is pre-1.0 (0.7.0, November 2026) and changes often, so pin its version.

## Milestones

v0.1 proves that people want the replay across AWS, GitLab and Kubernetes. Ranked causes and agents follow. Each phase ends at a gate, and the next starts only when the gate is met.

| Phase | Scope | Gate to the next phase |
| --- | --- | --- |
| v0.1 Replay changes | Kubernetes, AWS, GitLab; change sets; time slider and demo; SSO and audit log | 3 teams run it for a month |
| v0.2 Explain alerts | Ranked causes; service dependencies; Terraform, Argo CD; Slack summaries | Cause ranked top 3 in 4 of 5 incidents |
| v0.3 Agents, scale | MCP server; KubeNx changes panel; Postgres; GitHub, Flux, Helm | External security review passed |
| v1.0 Stable | Stable API and schema; upgrade path; docs, plugin guide; 3+ maintainers | |

No dates yet: they depend on how many hours a week go into the project. Set them after the changefeed trial.

## Risks and open questions

**Risks**

| Risk | Impact | Mitigation |
| --- | --- | --- |
| changefeed matures first | Tidemark has little left to add | One-week trial before coding; contribute if the gap is small |
| Radar adds AWS changes or a time slider | Loses its main difference | Lead with changes outside the cluster; ship the replay early |
| Overlap with KubeNx | Conflict of interest | Agree the scope with the KubeNx team before the first commit |
| Unrelated events are grouped together | The wrong change gets blamed | Merge only on exact IDs; label the rest “possibly related” |
| Service mapping is wrong or missing | Ranking misses the cause | Labels and tags first, `services.yaml` next; show unmapped changes |
| A credential leaks into storage | Users lose trust | No Secret access, masking tests in CI, external review before v1.0 |
| One maintainer burns out | Project stalls | Plugin collectors so others can own sources |

**Open questions**

1. Has the KubeNx team agreed to a separate project, and do they want to embed it?
2. Does your employer or client allow open-sourcing work done on company time? Check before the first public commit.
3. What does changefeed miss after a one-week trial?
4. Which 3 to 5 teams will run v0.1, and can they share 5 past incidents for testing?
5. Can those teams turn on Kubernetes audit logs, and what would that cost them?
6. How many hours a week can go into this?
7. Final name. Several GitHub projects already use “Tidemark”.
