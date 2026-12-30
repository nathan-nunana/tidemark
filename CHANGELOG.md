# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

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
- RBAC manifest for the agent, and a kind integration test in CI.
- Without `--demo`, the Replay screen shows the last 2 hours of changes, without health.
- Agents send heartbeats, and the server records the gaps between them. `POST /v1/heartbeat` and `GET /v1/gaps`.
- The agent reports changes it missed, marked "found late": on relist with diffs, and after a restart for objects written since its last heartbeat.
- Changes and Replay screens show found-late changes and the times an agent was offline.
- The agent reads Kubernetes audit events from an EKS CloudWatch Logs group or as an audit webhook, and names who made each change it can match exactly. `POST /v1/actors`.
- Secret changes from the audit log, with name, who and when, never the value.
- A change can carry several revisions (`revisions` replaces `revision`), and a change that shares revisions with two change sets merges them.
- GitLab webhooks for merges, finished pipelines and finished deployments at `POST /v1/webhooks/gitlab`, on a webhook-only listener (`--webhook-listen`, `--gitlab-webhook-secret`).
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
- Helm charts for the server and the agent in `deploy/helm`, tested in CI by installing them in kind.
- The agent checks at startup whether it can write to what it watches or read Secrets. It logs a warning, and the cluster's row on the Sources screen lists what it can also do.
- An install guide for EKS in `docs/install.md`.

### Changed

- `--webhook-listen` is now `--intake-listen`. It also takes agent changes, actors and heartbeats, and answers `/healthz`, so agents in a cluster can reach a server whose read API is still on loopback. `--gitlab-webhook-secret` is optional with it.
- The agent's RBAC moved from `deploy/kubernetes/agent.yaml` into its Helm chart.

### Fixed

- The agent's audit webhook intake serves HTTPS (`--audit-tls-cert`, `--audit-tls-key`). Over plain HTTP the API server sent no token, so every audit batch was refused and no actor was ever named.
- The agent logs refused and unreadable audit batches instead of dropping them silently.
- `kubectl scale` names its actor. The scale subresource has no write time, so the actor attaches only to the replica change the scale asked for.
