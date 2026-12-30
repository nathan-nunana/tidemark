# Slice 6b: per-source retention and the Sources screen

## Decisions

- **Retention.** `--retention-days` stays the default. `--source-retention
  kubernetes=30,cloudtrail=180` overrides it for the sources it names. Agent
  gaps and heartbeats follow the Kubernetes value, and the read audit log the
  default.
- **Names who.** CloudTrail always names the caller and GitLab the webhook's
  user. A cluster names who only when its agent reads the audit log, so the
  agent's heartbeat lists its readers (`cloudwatch`, `webhook`). An agent
  that sends no list shows as "not reported".
- **Rows.** One per Kubernetes cluster (from agents and stored changes), one
  per AWS account seen, and one for GitLab. CloudTrail and GitLab get a row
  before their first event when they are set up. Rows and their last events
  follow the reader's team scope.
- **Offline.** A cluster whose agent missed its heartbeats says so in words,
  in the failing colour. A cluster with no agent on record isn't called
  offline, because nothing is known about it.

## Tasks

1. Agent: send audit readers in each heartbeat. Server: store them
   (migration `0009_agent_audit.sql`).
2. `retention.rs` and the per-source delete in the store.
3. `GET /v1/sources`, scoped by team.
4. Web: Sources screen.
5. kind test: the Sources list says the cluster names who.
6. Docs: README, CHANGELOG, roadmap.
