# Audit log actors and Secret changes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Kubernetes changes name who made them when the cluster has an audit log, and Secret changes appear with name, who and when, never the value.

**Architecture:** The agent reads Kubernetes audit events from one or both of two sources. On EKS, it polls the control plane's CloudWatch Logs group. On self-managed clusters and kind, it receives them on an HTTP intake that the API server posts to as its audit webhook. For each successful write to a watched type, the agent builds the same `raw_ref` the watcher built, from the object's resource and the `resourceVersion` in the audit event's response, and posts `{raw_ref, actor}` to `POST /v1/actors`. The server sets the actor on that exact change while it is still `unknown`. If the change hasn't arrived yet, the server keeps the attribution and applies it when it does. Secret writes, which audit policies log at Metadata level only, become changes of their own, with no diff and no value.

**Tech Stack:** Rust 2024, axum 0.8 (now also in the agent, for the intake), aws-config and aws-sdk-cloudwatchlogs, sqlx 0.9, kube 5.3.

**Spec:** `docs/design.md` (Sources: "Kubernetes audit log"; "Kubernetes “who” needs audit logs"). Roadmap: v0.1 slice 3, third of three parts.

## Decisions (user, 2026-12-30)

- Two sources: CloudWatch Logs for EKS, and an audit webhook intake for clusters that can post audit events directly. EKS control-plane audit logs exist only in CloudWatch, so an EKS cluster with audit logging off keeps `unknown`.
- Actors reach stored changes through `POST /v1/actors`, matched on exact `raw_ref` only.
- Secret changes ship in this slice.

## Global Constraints

- Follow `CLAUDE.md`. `just check` passes with zero warnings at the end of every task.
- Never guess an actor. An audit event attributes a change only when its resource, namespace, name and `resourceVersion` all match. ConfigMaps are logged at Metadata level, with no `resourceVersion`, so their actors stay `unknown`.
- Audit events can carry request and response bodies, including env values. The agent parses only `auditID`, `stage`, `verb`, `user.username`, `objectRef`, `responseStatus.code`, `responseObject.metadata.resourceVersion` and `stageTimestamp`. It never logs or forwards a body.
- The intake needs its own bearer token (`--audit-token`). Without one, the agent doesn't start the intake, because anyone who can reach it could otherwise forge actors.
- The agent still has no Secret permission. Secret changes come only from the audit log.
- Commit scopes: `core`, `server`, `agent`, `web`, `docs`, `ci`. No co-author trailers.

## Review Focus

1. **An actor is attached only on an exact match.** Pinned in Task 1: `actor_attaches_only_to_unknown_change_with_same_raw_ref`.
2. **An attribution that arrives first is applied when the change arrives.** Pinned in Task 1: `pending_actor_applies_on_ingest`.
3. **Bodies never leave the parser.** Pinned in Task 2: `audit_event_keeps_no_body_fields`.
4. **The raw_ref from an audit event equals the watcher's.** Pinned in Task 2: `audit_raw_ref_matches_watcher_raw_ref`.
5. **A Secret change carries no value.** Pinned in Task 2: `secret_write_becomes_change_without_value`.
6. **The intake refuses requests without its token.** Pinned in Task 3: `intake_requires_token`.

---

### Task 1: `POST /v1/actors` on the server

- Migration `0004_attributions.sql`: `attributions (source TEXT NOT NULL, raw_ref TEXT NOT NULL, actor TEXT NOT NULL, received_at BIGINT NOT NULL, PRIMARY KEY (source, raw_ref))`.
- `Store::attribute(source, raw_ref, actor, now)`: updates the change if its actor is `unknown`; otherwise, if no change has that `raw_ref` yet, stores a pending attribution. `ingest` applies pending attributions to the changes it inserts, then deletes them. Retention deletes pending attributions older than a day.
- `POST /v1/actors` behind the ingest token: `[{"raw_ref", "actor"}]`, 1 to 1000 entries, source `kubernetes`. Actors are redacted like identity fields. Answers `202 {"attributed": n, "pending": m}`.

- [ ] Tests: `actor_attaches_only_to_unknown_change_with_same_raw_ref`, `pending_actor_applies_on_ingest`, `actors_endpoint_requires_token`.
- [ ] Commit `feat(server): attach actors from audit logs to stored changes`.

### Task 2: Audit events in the agent

- `audit.rs`: `AuditEvent` with only the fields listed above; `Resource` maps plural resource names of the seven watched types to their kind, for example `deployments` to `Deployment`, plus `secrets`.
- `fn read(event, cluster) -> Option<Found>`, where `Found` is `Actor { raw_ref, actor }` or `Secret(IncomingChange)`. Only `ResponseComplete` events of `create`, `update`, `patch` or `delete` with a 2xx code count.
- Actors post through `Server::attribute`, batched like changes.

- [ ] Tests: `audit_event_keeps_no_body_fields`, `audit_raw_ref_matches_watcher_raw_ref`, `secret_write_becomes_change_without_value`, `failed_or_read_requests_are_ignored`.
- [ ] Commit `feat(agent): read actors and Secret changes from audit events`.

### Task 3: Sources

- `--audit-listen <addr>` with `--audit-token`: an axum intake at `POST /audit` that takes a Kubernetes `EventList`.
- `--audit-log-group <name>`: polls `FilterLogEvents` on `kube-apiserver-audit` streams every 10 seconds, from the agent's `offline_since` (or now on a new cluster), and skips event IDs it has already read. AWS credentials come from the default chain (IRSA, Pod Identity or the environment).
- kind test: the cluster posts audit events to the intake through a webhook config, and the test checks the image change gains the actor `kubernetes-admin` and that a Secret change appears.

- [ ] Tests: `intake_requires_token`, `intake_reads_event_list`.
- [ ] Commit `feat(agent): take audit events from CloudWatch Logs or a webhook`.

### Task 4: Docs

- [ ] Design doc: audit sources, exact matching, ConfigMap limit, Secret changes. README: `/v1/actors`, the agent's audit flags and the IAM permission (`logs:FilterLogEvents` on the log group). CHANGELOG. Roadmap.
- [ ] Run `just check`, commit `docs: describe audit actors and Secret changes`.
