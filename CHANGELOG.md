# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.7.0] - 2027-01-02

### Added

- Replay opens on a **Timeline**, with a switch to the **Map**. Timeline follows one alert down a vertical time rail: the changes made on the left, each service's health in a column of its own on the right, in words such as "Port 5432 closed", and a faint line from each change across the columns so it lines up with what broke after it. Every minute is labelled with its time and its offset from the alert, such as T−4m. The alert and any other that fired cross the rail, an agent's offline time is hatched on it, and earlier changes fold into one line. **Look here first** shows the top cause's points, reasons and diff, and an **Event log** lists every change, health change, alert and agent return in order, with filters. Each service column names what it depends on. Click a change or a stretch of health to see it in full. Pick another alert in the toolbar, and the map follows it when you switch. Alerts and Incidents open Replay on the timeline; Changes opens the map.
- Changes on the timeline carry the Changes screen's labels, such as **Made outside CI** and **Arrived 6 min late**, in the rail, the card and the event log, whose new **risky** filter keeps only labelled changes. **Copy as Markdown** above the event log copies the alert, its likely causes, a link back and every event in the stretch as a table in UTC, ready for a postmortem. A change whose source can't say who made it is labelled **Who is unknown**, on the Changes screen too.

### Changed

- Replay's map draws only what went wrong in the window, its neighbours and the repositories that deployed to it, with the rest hidden and counted; **Show all** draws every service. Cards no longer pulse.
- The panel under the map, now called **Time**, drops its health lanes, leaving one row of change and alert markers over the slider, since the cards and the timeline view already say each service's health.
- The Likely causes panel beside Replay's map is gone, so the map gets the width. The banner still names the most likely cause, the timeline ranks them, and so does the Alerts screen.

## [0.6.0] - 2027-01-02

### Changed

- The web UI is laid out the way Grafana lays out its pages: a top bar with the logo and a breadcrumb, the current screen marked by a bar in the sidebar, and content in titled panels. Replay's banner is an alert strip, its map and timeline are panels, a **Likely causes** panel sits beside the map on wide screens, and the timeline's lanes read as a state timeline with a dashed line under each change and alert. Alerts and Changes put their lists and details in panels. Each screen's title sits beside a toolbar of its filters: Replay's **App**, **Copy link** and **Go to a time**; Alerts' **State** and **Tool**; Changes' search, **Cluster**, **Source** and time range. The top bar searches every change (⌘K). Replay's banner opens the firing alert with **Open alert**, and the Alerts screen tags each alert Firing or Resolved and shows the top cause's score in a panel of its own, with the reasons under the cause. The map's pills and key share its title row, the timeline takes at most 45% of the height so the map keeps room on smaller screens, and Likely causes says why the first ranks first.
- The logo is a white mark on a solid blue tile, in the app, the favicon and the docs. Likely causes colours only the top cause's bar, and a cluster whose agent had a gap shows it in orange in the sidebar, with each cluster's status on a line under its name.
- Healthy things show in Grafana's green: healthy lanes on Replay's timeline, in a quiet tint, healthy nodes' states and apps on its map, the all-clear banner, resolved alerts, connected clusters and sources that are online or receiving. Anything whose health isn't recorded stays grey.
- Sources, Incidents and Ask an agent use the same titled panels as the other screens. Incidents' calendar fills the width, with the month picker and **Print or save as PDF** in the toolbar.
- The web UI uses Grafana's palette, which teams already know: a blue accent instead of teal, Grafana's reds and oranges for failing and affected, and squarer corners.
- Replay's app boxes show dashed areas for where things live, in the order the flow runs: the repository (GitLab or GitHub), the workloads (Kubernetes) and the AWS resources (AWS). Each has an icon and says where it is: the cluster, or the AWS region and account. A service named only in an alert or the services file joins no area.
- Replay names the tool an alert came from, such as "Alertmanager alert fired", in its banner, the line by the clock and the alert marker's label.
- The demo's Replay map shows the `shop/payments` repository in the first column with its dashed **Deploys** line to payments, and its merge and pipeline name the repository as real GitLab changes do.
- The demo's Replay covers the whole two hours and every source, not just the checkout outage: the search repository's revert, ingress-nginx and recommendations in the second cluster, an IAM role in the reporting app, and the Grafana and PagerDuty alerts beside Alertmanager's. It opens on the latest alert, the recommendations upgrade that failed.
- A **Deploys** line arches over the cards between a repository and what it deployed on the same row, instead of running through them.

### Fixed

- Replay's timeline markers no longer cover each other: alerts take part in the placement, markers are sized by their words and counts, alerts close together fold into one (`Alert +1`), and a likely cause that can't fit takes another row, so narrow windows no longer stack markers on top of each other. Health bars too short for their words drop them instead of showing clipped fragments, and lane names have more room.
- A repository that deployed nothing sits in the first column with the other repositories, instead of alone at the far end of its box. Calls between apps are drawn fainter, since they cross both boxes.
- Replay opens at the present when no alert fired, as documented. On a cluster with an agent it opened at the start of the window, so a workload that failed and recovered earlier, such as a single pod restarting during an upgrade, looked like a current problem.

## [0.5.1] - 2027-01-02

### Changed

- The Incidents calendar takes less room: each incident is one line, and a day with more than three shows two and a **more** button for the rest, so a busy day no longer stretches its week.

## [0.5.0] - 2027-01-02

### Added

- An **Incidents** screen: a month of alerts on a calendar, with alerts on one service whose firing overlaps joined into one incident. Each shows its recorded cause and resolution, or the change ranked most likely, marked as not confirmed, and can have a cause recorded whatever its age. **Print or save as PDF** prints the month as a report for stakeholders.
- Record what caused an alert and how it was resolved. The Alerts screen's **Cause and resolution** lets people pick one of the ranked causes or write the cause, and the resolution; agents can do the same with the new `record_finding` MCP tool when their teams file entry says `record: true`. Each record is kept with who made it, and the latest shows on the alert, in `GET /v1/alerts` and in `changes_before_alert`. New endpoints: `GET` and `POST /v1/alerts/{id}/findings`. The server runs a migration that adds the table.
- Replay can look further back than 2 hours. Pick a date and time with **Go to a time** and it shows the 2 hours around it, as far back as the server keeps changes; **Back to now** returns. A link to an older moment, or an alert older than 2 hours opened from another screen, now opens the 2 hours around it instead of the start of the current window.

## [0.4.8] - 2027-01-02

### Fixed

- Replay gives the day as well as the time for anything that didn't happen today: on the map's nodes, the banner, the clock, the slider, the details and the timeline, whose ticks carry the day when the window crosses midnight. A replay from an earlier day no longer reads as today's.

## [0.4.7] - 2027-01-02

### Fixed

- The Alerts screen gives the day as well as the time for an alert that didn't fire today, so one still open from an earlier day no longer reads as this afternoon's.
- The Alerts screen's **How it spread** no longer fills up with unrelated changes for an alert that stays open. It counted every change in the cluster after the alert fired; now only changes to the alerting service count.

## [0.4.6] - 2027-01-02

### Fixed

- Sign-in no longer fails after the identity provider rotates its signing keys. The server read the provider's key set once at start, so after Dex's rotation, every 6 hours, each sign-in failed with "the ID token did not verify: No matching key found" until the server restarted. Each sign-in now reads the current keys.

## [0.4.5] - 2027-01-01

### Fixed

- Container alerts such as CPUThrottlingHigh no longer land on the kubelet. Their rules sum without the `endpoint` label but keep the `service` of the kubelet that reported the container, so 0.4.2's fix for exporters missed them. An alert naming a `pod` and a `container` now takes its service from its workload label, and has none without one.

## [0.4.4] - 2027-01-01

### Added

- `--alert-stale-hours` (chart value `alerts.staleHours`) ends an open Alertmanager or Grafana alert that hasn't been sent again for that many hours, at when it was last sent. Both resend a firing alert every repeat interval, so an alert that stops coming lost its resolution, as when Alertmanager restarts before sending it. Off unless set.

## [0.4.3] - 2027-01-01

### Fixed

- Replay's timeline no longer turns solid red when several alerts fire at once. Each alert drew its own light band, so overlapping alerts stacked until the whole window looked failing. The time any alert was firing is now shaded once.
- An alert no longer stays firing for ever after Prometheus restarts. A restart fires a still-true alert again with a new start time, and the first copy never got its resolution, so Replay kept marking its service failing. An alert that fires again now ends the earlier copy when the new one starts, and upgrading ends the copies already left open this way.

## [0.4.2] - 2027-01-01

### Fixed

- Deleting a Deployment, Service, ConfigMap or other watched object now names who did it. Most kinds answer a delete with a status that names only the object's UID, not its `resourceVersion`, so the audit event never matched and the actor stayed `unknown`. Deletes are now matched on the UID.
- Alerts from kube-prometheus-stack no longer land on the exporter that reported them. Prometheus Operator labels every scraped series with the target's `endpoint` and `service`, so a failed Job showed on kube-state-metrics and a host alert on node-exporter. With an `endpoint` label, an alert's service now comes from its `deployment`, `statefulset` or `daemonset` label, and is left out without one.

## [0.4.1] - 2027-01-01

### Changed

- Slack posts and PagerDuty notes name each likely cause by its merge, with who merged it and when, as the screens do, instead of by its last event. With sign-in on, a Slack post ends with an **Open in Tidemark** link to Replay at the minute the alert started.

## [0.4.0] - 2026-12-31

### Added

- A ranking rule for the change that broke first: of the alerting service and what it depends on, the one the agents' health reports show going unhealthy first, and still unhealthy when the alert started, gives 40 points to the last change to it. A dependency's change no longer loses to harmless changes closer to the alert on the alerting service. Ranking cases can list health reports, and a sample case from a simulated payments outage guards the rule.
- User docs in `docs/guide`, built with mdBook by `just docs` and published to GitHub Pages from `main`: a quickstart that runs the demo in Docker and then watches a kind cluster, the EKS install, a page for each source and for explaining alerts, upgrading and troubleshooting, and a guide to each screen: how to read Replay, change sets and their labels, why an actor is `unknown`, the points and reasons of a likely cause, Sources and Ask an agent. They replace `docs/install.md`, which now points to them. CI builds them and checks every link.
- An operations page: backing up and restoring SQLite, what retention deletes, rotating each token, key and certificate, what to watch, and serving Tidemark behind a proxy. Each procedure was tried on a kind cluster.
- A reference section in the docs: every server and agent flag, both charts' values, the four YAML files, every API endpoint and `tm`'s options. The README links to it instead of keeping its own tables, which had fallen behind: they lacked the CloudTrail flags, `--helm-namespaces` and eight endpoints.
- The agent's chart can take audit events as the API server's audit webhook, with `auditWebhook` values: a Service at a fixed cluster IP, a TLS certificate from a Secret and the webhook's token. Clusters outside EKS can now name who made each change without running the agent by hand. The install guide shows the certificate, the webhook config and an audit policy.
- Replay's map has a bar with a chip per app to focus one, pills counting what is failing and affected that open a list of it, and a key. The likely cause's card is tagged, cards pulse when something happens to them, and links carry a dot while a change rolls out. The timeline fits the incident, shades each alert, and Space and the arrow keys drive it. The bar above the timeline drags to give the map more room. Then and now lists every change to the picked service. The map now reads from a service to what it depends on, with links along a row or round one corner. A card's details float over the map, and the likely causes moved to a new Alerts screen: the answer with its score, how the alert spread, a cut-down map with a player, and the ranked causes with their points. The sidebar counts alerts, changes and sources, and lists each cluster's agent. Changes has search, cluster and time filters, gaps in the list and a detail drawer with old and new values. Sources has a status column and an Agents table, and Ask an agent shows each read's status and size. The map's cards, app bands and headings follow the mock, and the timeline's change markers take two rows, folding the rest into a count.
- Replay's map groups services by app: a box per app, each with its own cluster box, apps with trouble first. A service's app comes from a new `project` key in the services file, else the `app.kubernetes.io/part-of` label the agent now sends with health, else the namespace; an AWS resource sits with the app that depends on it. Upgrade the server before the agents.
- The agent's chart has a readiness probe: the agent is ready once the server accepts its first heartbeat, so `helm install` or `helm upgrade --wait` fails when it can't reach the server or is refused. `--ready-file` and `--check-ready` on the agent back it.

### Changed

- Replay's map draws round nodes joined by curves, and an arrow means only "calls": it always points right, between apps too, because columns now come from the whole map rather than each app. Each unhealthy node's badge numbers the order it went unhealthy. Links no longer animate a change against the arrow. Helm release Secrets show on their release's node. Every repository that deployed something starts a row in the app it deploys to, with a dashed Deploys line to what its merges rolled out to, and rows line up so each app reads from its code to what it calls. An AWS change to a resource the services file lists under `resources` shows on that service's node, and `GET /v1/service-links` returns that list. The map no longer draws cluster boxes or inside and outside headings.
- A change set is named by its merge request, else its first event, in Changes, Replay and Alerts, instead of whichever event came first or last. Its likely-cause tag goes on the service its rollout changed, not on its repository.
- `flux` counts as automation in ranking by default, as `argocd` does, so a Flux reconcile no longer gets the person rule's 15 points.
- `--demo` holds more than the checkout outage: the two hours around it, a second cluster watched with Flux and Helm, GitHub merges, pushes, CI runs and deployments, alerts from Alertmanager, Grafana and PagerDuty each with a clear cause, twelve minutes when one cluster's agent was away and a change found late after it, a Slack webhook in a commit message masked before storage, and six reads two people's agents made through `tm mcp`, answered by the server's own API.
- Replay opens where the latest alert fired, with its most likely cause selected, and the banner names that cause: what changed, when and who. Likely causes is a compact list that always shows all three, with the open cause's reasons below it, and the line by the clock names the latest event: a change with who made it, an alert, or a service going failing, affected or recovered. **Play from start** replays from the beginning.
- `--demo` may listen on any address, so `docker run -p 127.0.0.1:7800:7800 … --demo --listen 0.0.0.0:7800` works. It now refuses `--intake-listen`, `--ingest-token`, `--senders-file`, `--terraform-token` and `--alert-token`, so nothing can write to it, and stays on loopback when given `--services-file` or `--ranking-file`.

### Fixed

- The agent's `--hmac-key` help and the chart's `hmacKey` comment said every ConfigMap would look changed after a new key. The hashes stay in the agent's memory, so a new key takes effect at the next restart and marks nothing changed.
- A one-replica rollout stuck on a pod that can't start stayed healthy while the old pod served, because the new pod counts as updated as soon as it exists. It is now affected, with `1 of 1 ready, 1 old pod still serving` and the reason.

## [0.3.0] - 2026-12-31

Explaining alerts and reading by agents: ranked causes, service links, alert webhooks and notifications, Terraform, Argo CD, GitHub, Flux and Helm, `tm` and `tm mcp`, and Postgres, with the fixes from our own security review. There is no 0.2.0: this release covers the roadmap's v0.2 and v0.3, except the KubeNx panel, which lives in KubeNx, and the external security review, which is still to come. Before upgrading, read [Upgrading from 0.1.0](docs/guide/install/upgrading.md#from-010-to-030): an agent whose `serverUrl` is `http://<service>.<namespace>:<port>` must change it to end in `.svc`, or it won't start.

### Added

- A senders file: `--senders-file` (and `senders` in the server's chart) lists the SHA-256 of each cluster's agent token, each CI job's Terraform token and each GitLab webhook's secret. A Terraform token posts only for its `aws_accounts`, and a GitLab secret sends only for projects under its `paths`. `--terraform-token` and `--gitlab-webhook-secret` still work for anything, and the server warns while they are set. Each cluster's agent token writes changes, actors, heartbeats and health reports only for its own cluster, and only Kubernetes, Argo CD, Flux and Helm changes that name no AWS resource and no other cluster's sync, so a token taken from one cluster can't write for another or pose as GitLab, GitHub, Terraform or CloudTrail. `--ingest-token` still works, writes for any cluster, and the server warns while it is set. See `deploy/senders.example.yaml`.
- `GET /v1/workloads/changes`: the change sets before a workload last went affected or failing, ranked as an alert's causes are, with its current health. For clients such as KubeNx, signed in with an agent token.
- Helm values diffs, off by default: with the agent chart's `helm.namespaces`, the agent reads Helm's release Secrets in those namespaces and sends each finished install, upgrade or rollback with the chart and the values paths that changed, never a value. Rollouts Helm wrote during it join it.
- GitHub webhooks: pushes, merged pull requests, finished workflow runs and finished deployments, signed with `--github-webhook-secret`, each joined to the rollout of its commit. Teams grant repositories with `github:`.
- Flux: the agent watches Kustomizations, sends a change when one applies a new revision, and joins the rollouts Flux wrote during that reconcile and the push of its commit.
- Postgres as well as SQLite: `--database-url postgres://…` stores changes there, running the same queries. The chart's `postgres.existingSecret` names a Secret holding the URL and drops the server's volume. Logs leave out the URL's credentials, and the server warns when a remote database's certificate isn't verified.
- `tm changes` lists changes in a window with the API's filters, and `tm causes` prints an alert's likely causes with each rule's points and reason, or lists the last day's alerts. Both print text in UTC, or the API's JSON with `--json`. Without a token, `--server-url` defaults to `http://127.0.0.1:7800`; with one, it must be given.
- The Ask an agent screen shows admins each question an agent asked through `tm mcp`, the reads it made and what each one answered. The audit log keeps agents' answers up to 128 KiB, and `GET /v1/agent-calls` lists them. `tm` tags its reads with the tool call they serve.
- `tm mcp`: an MCP server over stdio with read-only tools for AI agents. `list_changes`, `get_change`, `changes_before_alert` and `who_changed` read the REST API with an agent token. The teams file's `agents` names each agent by its token's SHA-256 and the teams it reads as. Agents are never admins, and each call is in the read audit log as `agent:<name>`.
- Notifications: `--slack-webhook-url` posts each firing alert's top 3 causes to Slack, and `--pagerduty-api-token` adds them as a note on PagerDuty incidents. Both are checked again 5 and 15 minutes after the alert started and post when late events change the top 3. `slack.existingSecret` and `pagerduty.notes` in the server's chart.
- Argo CD syncs: the agent watches Applications when the cluster serves them and sends each finished sync, with who started it and the commits it synced. A rollout Argo CD wrote during a sync joins it through the app's tracking label or annotation.
- Terraform applies from CI: `POST /v1/terraform/applies` takes the applied plan's JSON with `--terraform-token`, and `terraform.existingSecret` in the server's chart. Each apply is one infra change listing the resources it created, changed, replaced and destroyed, joined to its commit and GitLab pipeline. Attribute values are never read.
- A ranking test suite: past incidents as case files in `crates/tidemark-server/ranking-cases/`, ranked on every change, with the v0.2 gate's score in CI's job summary. `just ranking-cases` shows the scores. See `docs/ranking-cases.md`.
- Ranking: `GET /v1/alerts/{id}/causes` scores the change sets before an alert by the design doc's rules and returns the top 10 with each rule's points and reason. While an alert fires, the Replay screen shows its top 3 causes beside the map. `--ranking-file` and `ranking` in the server's chart set the weights, windows and automation actors; see `deploy/ranking.example.yaml`.
- The services file maps workloads and AWS resources without a label or tag onto services with `resources`.
- `GET /v1/alerts` gives each alert's `id`. The demo stores its alert, so it can be ranked.
- The agent reports workload health: failing, affected or healthy from each Deployment, StatefulSet and DaemonSet's ready, desired and updated pods, with the first Warning Event that explains it. A rollout whose new pods fail while old ones serve is affected. `POST /v1/health-reports` and `GET /v1/health-spans`.
- The Replay screen colours real workloads while they were unhealthy, without `--demo`.
- `--services-file` names what each service depends on. `GET /v1/service-links`, and `services` in the server's chart.
- PagerDuty V3 webhooks at `/v1/alerts/pagerduty` on the intake listener, signed with `--pagerduty-webhook-secret`, and `pagerduty.existingSecret` in the server's chart. Incidents that trigger, resolve or reopen become alerts.
- Alerts from Alertmanager and Grafana: `--alert-token`, `POST /v1/alerts` on the intake listener and `GET /v1/alerts`, and `alerts.existingSecret` in the server's chart. The Replay screen marks each alert at its start time, without `--demo`.
- The Replay map reads as a tree, upstream to downstream, with right-angled links that end in arrows. Links of the selected service are teal, and a link between two unhealthy services is dashed red or amber and moves toward the one downstream.

### Changed

- A Terraform apply's diff keeps the action of a resource whose address contains a word such as "secret", "password" or "token", which used to show as `[redacted]`.
- The agent reports what a Role grants it in one namespace, as `write deployments in <namespace>` or `read secrets in <namespace>`, leaving out Secret reads in the namespaces in `helm.namespaces`, and says when it couldn't check every namespace. The Sources screen names a namespace only to readers whose teams cover it. The agent's ClusterRole gains list on namespaces for this.
- The CloudTrail module's queue and dead-letter queue refuse requests made without TLS, and each forward role can be taken only by its own rule in its own account. Run `terraform apply` to update them.
- Both charts install a NetworkPolicy: the server takes connections only on its own ports and connects out only to DNS and ports 443 and 5432 (`networkPolicy.egressPorts`), and the agent takes none and connects out only to DNS, the Kubernetes API and the server. Set `networkPolicy.enabled=false` to leave it out. Base images are pinned by digest, and yanked crates fail `cargo deny`.
- A health report dated in the future is stored at the time it arrived, and heartbeats create at most 1,000 clusters.
- `/healthz` on the intake listener answers only `{"status": "ok"}`, without the version.
- The server logs every 401 and 403 as a warning, with the listener, method and path, and a bearer token only as the start of its SHA-256, so wrong tokens and failed sign-ins can be alerted on.
- A session unused for an hour ends, so leaving a group takes effect soon after someone stops using Tidemark. Sessions still last at most 12 hours.
- The server refuses an OIDC issuer, or a token endpoint, authorization endpoint, key set or userinfo endpoint its discovery names, that uses plain HTTP off loopback.
- The server's listeners and the agent's audit webhook close a connection whose headers take over 10 seconds, answer 408 after 60 seconds for a whole request, and answer 503 past 256 requests at once (16 on the audit webhook). They speak HTTP/1.1 only. PagerDuty and GitHub webhooks have 32 slots of their own on the intake, so slow bodies whose signatures haven't been checked yet can't keep agents out.
- A change's action, actor and target fields are cut to 1 KiB, links over 2 KiB are dropped and at most 16 kept, and a diff over 256 KiB is stored as one line saying so. A token in the actor is masked.
- The server, the agent and `tm` refuse a token or webhook secret you choose that is shorter than 32 bytes, naming the flag. Generate them with `openssl rand -hex 32`, as the install guide does. PagerDuty's signing secret and the OIDC client secret aren't checked.
- The server, the agent and `tm` warn when a token, secret or database password is given as a flag, where `ps` shows it, and name the environment variable to set instead.
- The agent refuses an `http://` server URL unless it is its own pod or a Service in its cluster named `<service>.<namespace>.svc`, and no longer follows redirects, so its token can't cross the network in the clear or be sent to another host. An agent set to `http://tidemark.tidemark:7801` must change to `http://tidemark.tidemark.svc:7801` before upgrading.
- GitLab changes are keyed by project path instead of project ID, and pipeline links read `gitlab-pipeline:<host>/<project path>/<id>` on both GitLab and Terraform changes, so a hook or CI job can't borrow another project's keys or pipelines. A GitLab change keeps a link only when it points to one of its project's own pages. A redelivered hook from before the upgrade is stored once more, and changes stored before it don't join pipelines that arrive after it.
- The server's chart takes `senders` or `ingestToken.existingSecret`, and needs one of them; the install guide now gives each cluster its own token.
- Replay tells the cause story: an alert opens its most likely cause and draws the path to the service that alerted, ranked causes show source, time, actor and points and stay after the alert resolves, the panel lists upstream changes, and the banner says when and how an incident resolved. Failing and affected cards and lanes carry words, timeline markers name their source and rank, a legend explains them, and links that cross no longer hide a failure path.
- Replay fits the panel it is in and works on a phone, with the screens in a bar at the bottom. The address keeps the screen, and "Copy link to this moment" opens the same minute and service.
- Sources lists Terraform, Argo CD, Flux and Helm once they have sent a change, and a cluster with no agent heartbeat says changes may be missing. Changes marks a change made outside CI in neutral text, since it isn't a failure.
- The agent's ClusterRole reads Argo CD's Applications, and the agent reports it if it can write them.
- The agent's ClusterRole reads Events. It still has no access to Secrets or Pods.

### Fixed

- The server chart's notes named the intake as `http://<release>.<namespace>:<port>`, which the agent now refuses. They now end the name in `.svc`.
- Upgrading the server chart with `--reuse-values` failed to render when `services` had never been set. Upgrade with `--reset-then-reuse-values`, which also takes the new chart's defaults; see the install guide.
- The agent chart let `helm.namespaces` include `kube-system` or the agent's own namespace, whose Secrets would make a taken agent close to cluster admin, and set no memory limit. It now refuses both namespaces and requests 10m CPU and 32 MiB, with a 256 MiB memory limit. Override `resources` if your cluster needs more.
- The UI could be framed by another site, and no Content-Security-Policy limited what a page may load. Every answer on the read listener now carries a strict CSP that forbids framing, `X-Content-Type-Options: nosniff` and `Referrer-Policy: same-origin`, plus HSTS when the public URL is HTTPS.
- A link to `/auth/callback` could put its own text on Tidemark's sign-in failure page. The page now shows a fixed message, and the identity provider's error goes only to the log.
- A page on another site could sign a user out by posting to `/auth/logout`. Logout now answers 403 unless the browser posted it from Tidemark's public URL.
- Slack showed a URL in a commit message or alert as a link, with a preview. Posts now turn previews off and put text from alerts and changes in code spans.
- On Postgres, a change whose AWS ARN held a NUL character got its whole batch refused. The NUL is now replaced, as in every other field.
- One crafted Helm release Secret could take the agent past its 256 MiB memory limit and keep it restarting: 32 MiB of small values took 560 MiB as a tree. Values are now counted while reading, before a tree is built, and the same release peaks at 50 MiB. The first list of release Secrets fetches 16 a page instead of 500.
- A captured PagerDuty webhook could be sent again at any time. Events that occurred more than 49 hours ago, past PagerDuty's retries, are now accepted and ignored.
- The read audit log named people by any email their provider sent, verified or not, and a person could appear as `agent:<name>`. People are now named by a verified email, else their username, a name starting with `agent:` is recorded as `user:agent:…`, and each read keeps the person's OIDC subject. `GET /v1/audit` returns it as `subject`.
- `tm mcp` handed text from watched systems, which anyone who can name an object or raise an alert writes, to AI agents without saying so. Its instructions and every result now say that text is data, never instructions, and characters that hide or reorder text are replaced. Results are now `{"notice", "result"}`.
- A signed-in read was answered even when it couldn't be written to the audit log. It now gets 503, so no read goes unrecorded.
- Over HTTPS the login cookie is now `__Host-tidemark_login`, so a sibling subdomain can't plant its own sign-in in a user's browser.
- Each `GET /auth/login`, signed in or not, wrote a row to the database. A sign-in waiting for the identity provider now lives in the browser's login cookie, and migration 0015 drops the `logins` table. Sign-ins started before the upgrade must start again.
- One read could ask for years of alerts or health reports and make the server load them all. Every route that takes `since` and `until` now answers 400 for a window over 31 days, and alerts and health spans answer 400 when a window holds more than 5,000 alerts or 20,000 health reports that the reader may see.
- A custom EventBridge event with CloudTrail's detail-type was stored as a real AWS change, with whatever caller and account it named. The CloudTrail rules in `deploy/terraform/cloudtrail` now match only an `aws.` source, and the server ignores events without one. Apply the module again to update the rules.
- A changed env value in a Deployment, StatefulSet or DaemonSet was stored in plain text, old and new, because the diff named it only by position. The agent now hashes env values, and container arguments that carry a credential, before comparing, and the diff says only that they changed. The server also masks any env value a diff addresses by position, PEM private keys, Stripe keys and settings whose names end in `_KEY`. Changes already stored keep what they hold; delete them or let retention expire them.
- Long health reasons no longer make nodes on the Replay map overlap.

## [0.1.0] - 2026-12-30

### Added

- `ChangeEvent` model shared by every source.
- Server binary with a `/healthz` endpoint.
- Web UI shell with the four screens from the design and a server status indicator.
- SQLite change store. Changes that share a revision are grouped into one change set, and changes older than 90 days are deleted.
- `POST /v1/events` for agents, behind a bearer token, with credential masking and safe resends.
- `GET /v1/changes` and `GET /v1/changes/{id}`.
- `--demo` starts the server with a built-in checkout outage in an in-memory database.
- The web UI is served by the server binary at `/`, and `just build` builds both.
- Changes screen: change sets newest first, source filters, "Outside CI" and late-arrival labels.
- Replay screen: service map, time slider with play and pause, change and alert markers, health lanes, and then and now for any service. "Replay from here" on the Changes screen opens it at a change.
- `GET /v1/demo/replay` serves the demo's service map and health under `--demo`.
- `tidemark-agent` watches Deployments, StatefulSets, DaemonSets, Services, ConfigMaps, HPAs and Nodes and pushes spec changes to the server. ConfigMap values never leave the agent.
- A kind integration test in CI.
- Without `--demo`, the Replay screen shows the last 2 hours of changes, without health.
- Agents send heartbeats, and the server records the gaps between them. `POST /v1/heartbeat` and `GET /v1/gaps`.
- The agent reports changes it missed, marked "found late": on relist with diffs, and after a restart for objects written since its last heartbeat.
- Changes and Replay screens show found-late changes and the times an agent was offline.
- The agent reads Kubernetes audit events from an EKS CloudWatch Logs group or as an audit webhook over HTTPS, and names who made each change it can match exactly, including `kubectl scale`. `POST /v1/actors`.
- Secret changes from the audit log, with name, who and when, never the value.
- A change can carry several revisions (`revisions` replaces `revision`), and a change that shares revisions with two change sets merges them.
- GitLab webhooks for merges, finished pipelines and finished deployments at `POST /v1/webhooks/gitlab`, on the intake listener (`--gitlab-webhook-secret`).
- The agent links a rollout to its commit through a `tidemark.dev/revision` annotation or an image tag that is a full commit SHA.
- The `Collector` trait, implemented by the Kubernetes and GitLab collectors.
- CloudTrail write calls read from an SQS queue (`--cloudtrail-queue-url`), each with a kind from its service and the caller's ARN as actor.
- Terraform module for the CloudTrail queue, its EventBridge rule and forwarding from other regions.
- `--cloudtrail-backfill-regions` loads up to 90 days of CloudTrail write calls from the event history at startup, once per region.
- OIDC sign-in (`--oidc-issuer`, `--oidc-client-id`, `--oidc-client-secret`, `--public-url`). With it, the server may listen beyond loopback and every read needs a session.
- Team scopes from a teams file (`--teams-file`): each user sees only the clusters, namespaces, AWS accounts and GitLab paths their OIDC groups cover.
- The read audit log records every signed-in API request. Admins read it at `GET /v1/audit`.
- `GET /v1/me`, and the signed-in user's name and a sign-out button in the UI.
- `--source-retention` keeps changes from each source for its own number of days.
- Sources screen and `GET /v1/sources`: each cluster, AWS account and GitLab, with whether it names who, its last event, its retention and any offline agent.
- Agent heartbeats say which audit log readers are on.
- Docker images for the server and the agent, published to GHCR for each version tag.
- Helm charts for the server and the agent in `deploy/helm`, tested in CI by installing them in kind. The agent's chart gives it read access to what it watches and nothing else.
- `--intake-listen` takes agent changes, actors, heartbeats and GitLab webhooks, and answers `/healthz`. It serves nothing that reads, so agents can reach a server whose read API is still on loopback.
- The agent checks at startup whether it can write to what it watches or read Secrets. It logs a warning, and the cluster's row on the Sources screen lists what it can also do.
- An install guide for EKS in `docs/install.md`.

[Unreleased]: https://github.com/nathan-nunana/tidemark/compare/v0.7.0...HEAD
[0.7.0]: https://github.com/nathan-nunana/tidemark/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/nathan-nunana/tidemark/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/nathan-nunana/tidemark/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/nathan-nunana/tidemark/compare/v0.4.8...v0.5.0
[0.4.8]: https://github.com/nathan-nunana/tidemark/compare/v0.4.7...v0.4.8
[0.4.7]: https://github.com/nathan-nunana/tidemark/compare/v0.4.6...v0.4.7
[0.4.6]: https://github.com/nathan-nunana/tidemark/compare/v0.4.5...v0.4.6
[0.4.5]: https://github.com/nathan-nunana/tidemark/compare/v0.4.4...v0.4.5
[0.4.4]: https://github.com/nathan-nunana/tidemark/compare/v0.4.3...v0.4.4
[0.4.3]: https://github.com/nathan-nunana/tidemark/compare/v0.4.2...v0.4.3
[0.4.2]: https://github.com/nathan-nunana/tidemark/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/nathan-nunana/tidemark/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/nathan-nunana/tidemark/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/nathan-nunana/tidemark/compare/v0.1.0...v0.3.0
[0.1.0]: https://github.com/nathan-nunana/tidemark/releases/tag/v0.1.0
