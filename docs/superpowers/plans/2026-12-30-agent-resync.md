# Agent resync, found late and gaps Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Changes made while an agent couldn't see them still reach Tidemark, marked "found late", and the time an agent was offline shows as a gap on the Changes and Replay screens.

**Architecture:** The agent posts a heartbeat every 30 seconds. The server keeps each cluster's last heartbeat, records a gap when one arrives more than 2 minutes after the last, and answers with the previous time. The agent gets that answer before it starts watching. On its first list, it reports objects written after that time as found late, without a diff, because the old spec is gone. When a watch relists while the agent keeps running, it compares the list with what it knew and reports the differences as found late, with diffs. Changes carry a new `found_late` field. A resend of the same `resourceVersion` has the same `raw_ref`, so the server stores it once.

**Tech Stack:** Rust 2024, axum 0.8, sqlx 0.9, kube 5.3, React 19.

**Spec:** `docs/design.md` (Requirements: "Gaps are visible"; Collectors: "Agents push to the server"). Roadmap: `docs/roadmap.md`, v0.1 slice 3, second of three parts.

## Global Constraints

- Follow `CLAUDE.md`. `just check` passes with zero warnings at the end of every task.
- A found-late change says what it knows and no more. After a restart the old spec is unknown, so there's no diff, and `occurred_at` is the object's last write.
- The heartbeat sits behind the ingest token, like `POST /v1/events`. `GET /v1/gaps` sits behind the loopback Host guard, like the other reads.
- Gaps follow the same retention as changes.
- SQL stays portable: `found_late` is an `INTEGER` 0 or 1.
- Commit scopes: `core`, `server`, `agent`, `web`, `docs`. No co-author trailers.

## Review Focus

1. **Changes made while the agent was down are found.** Pinned in Task 3: `first_list_reports_objects_written_since_last_heartbeat`.
2. **Changes made while a watch was down are found, with diffs, and deletions too.** Pinned in Task 3: `relist_reports_differences_as_found_late`.
3. **A brand-new cluster doesn't report its whole history.** With no previous heartbeat, the first list is a silent baseline. Pinned in Task 3: `first_list_without_previous_heartbeat_is_silent`.
4. **A gap is recorded once, from the last heartbeat to the next.** Pinned in Task 2: `late_heartbeat_records_a_gap`. A cluster silent right now shows as an open gap. Pinned in Task 2: `silent_cluster_shows_an_open_gap`.
5. **Old events and old agents still parse.** `found_late` defaults to false. Pinned in Task 1: `found_late_defaults_to_false`.

---

### Task 1: `found_late` on changes

- `IncomingChange` and `ChangeEvent` gain `found_late: bool`, default false, left out of JSON when false. `from_incoming` copies it.
- Migration `0003_found_late_and_gaps.sql`: `change_events.found_late INTEGER NOT NULL DEFAULT 0`; tables `agents (cluster TEXT PRIMARY KEY, last_seen BIGINT NOT NULL)` and `gaps (cluster TEXT NOT NULL, started_at BIGINT NOT NULL, ended_at BIGINT NOT NULL)`.
- The store writes and reads `found_late`.

- [ ] Tests: `found_late_defaults_to_false` (core), `found_late_round_trips_through_the_store` (server).
- [ ] Commit `feat(core): mark changes found late`.

### Task 2: Heartbeats and gaps on the server

**Interfaces:**
- `Store::heartbeat(cluster, now) -> Option<OffsetDateTime>`: upserts `last_seen`, records a gap `(previous, now)` when `now - previous > 2 min`, and returns the previous time.
- `Store::gaps(since, until, now) -> Vec<Gap>`: gaps that overlap the window, plus an open gap (`to: None`) for each cluster last seen more than 2 minutes before `now`.
- `POST /v1/heartbeat` with the ingest token, body `{"cluster": "..."}`, answers `{"previous": "<RFC 3339>" | null}`.
- `GET /v1/gaps?since=2h&until=...` answers `{"gaps": [{"cluster", "from", "to"?}]}`.
- Retention deletes gaps that ended before the cutoff.

- [ ] Tests: `first_heartbeat_has_no_previous`, `late_heartbeat_records_a_gap`, `prompt_heartbeat_records_no_gap`, `silent_cluster_shows_an_open_gap`, `heartbeat_requires_ingest_token`, `gaps_endpoint_lists_window`.
- [ ] Commit `feat(server): record agent heartbeats and gaps`.

### Task 3: Resync in the agent

**Interfaces:**
- `Server::heartbeat(cluster) -> Result<Option<OffsetDateTime>, SendError>`.
- At startup, the agent retries the first heartbeat with backoff until it succeeds, then starts the watchers with its answer. Heartbeats then repeat every 30 seconds.
- `Tracker::new(cluster, hasher, offline_since: Option<OffsetDateTime>)`; `on_event` returns `Vec<IncomingChange>`.
  - First list, `offline_since` set: an object whose latest write is after it becomes a found-late `create` (created after it) or `update`, without a diff, reading "created while the agent was offline" or "changed while the agent was offline".
  - Later lists: compared with what was known. A difference is a found-late `update` with a diff, a new object a found-late `create`, and a missing object a found-late `delete` dated when the list finished.
- The tracker keeps each object's service label with its compared value, so a delete found on relist names its service.

- [ ] Tests: `first_list_reports_objects_written_since_last_heartbeat`, `first_list_without_previous_heartbeat_is_silent`, `relist_reports_differences_as_found_late`, plus the existing tracker tests.
- [ ] Commit `feat(agent): find changes made while the agent or a watch was down`.

### Task 4: UI

- Changes screen: a found-late event says "Found after the agent was offline", and its change set says "Found late", in grey text. When gaps overlap the window, a line under the heading names each: "The agent for kind was offline from 14:02 to 14:09."
- Replay: gaps from `GET /v1/gaps` for the window draw as a grey hatched band on the changes row, with the same words as its label.

- [ ] Tests in `changes.test.ts` and `App.test.tsx`.
- [ ] Commit `feat(web): show found-late changes and agent gaps`.

### Task 5: Docs

- [ ] Design doc data model gains `found_late`. README: heartbeat and gaps endpoints. CHANGELOG. Roadmap.
- [ ] Run `just check`, commit `docs: describe resync, found late and gaps`.
