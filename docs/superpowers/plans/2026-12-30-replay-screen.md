# Replay screen Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The Replay screen plays back the demo incident: a service map whose nodes change state over time, a time slider with play and pause, markers for changes and the alert, and "then and now" for the selected service.

**Architecture:** Health and alerts have no source until the Kubernetes agent (slice 3) and alert webhooks (v0.2). For now the demo's service map, health spans and alert are a second fixture, served at `GET /v1/demo/replay` only when the server runs `--demo`, with times shifted by the same amount as the demo changes. The Replay screen reads that endpoint and `GET /v1/changes` for the replay window, and works out every node's state at the slider's time in the browser.

**Tech Stack:** Rust 2024, axum 0.8, React 19, zod 4, Tailwind 4, vitest.

**Spec:** `docs/design.md` (Requirements 3, Interfaces, Product design). Roadmap: `docs/roadmap.md`, v0.1 slice 2, second part. Ranked causes are v0.2 and stay out.

## Global Constraints

- Follow `CLAUDE.md`. `just check` passes with zero warnings at the end of every task.
- Nothing in the replay is drawn from looks: a change shows on a node only when its target name or service matches that node.
- Red marks failing and amber marks affected, and both always come with words: the node's status text, the banner title and the lane segment's label.
- Teal is the only accent: the selected node, the playhead and the main action. At most one solid teal button in view.
- `GET /v1/demo/replay` sits behind the same loopback Host guard as the other reads.
- Commit scopes: `server`, `web`, `docs`. No co-author trailers.

## Review Focus

1. **The replay and the changes line up.** Both fixtures shift by the same amount, from one `now`. Pinned in Task 1: `replay_window_matches_demo_changes`.
2. **The fixture can't point at nodes that don't exist.** Pinned in Task 1: `replay_fixture_refers_only_to_known_services`.
3. **Without `--demo` the endpoint says why it is empty** and how to see the demo. Pinned in Task 1: `replay_is_404_without_demo`.
4. **State at a time is exact at the edges:** a span covers `from` up to but not including `to`. Pinned in Task 2: `status_spans_include_from_and_exclude_to`.
5. **A change lands on one node.** Target name wins over service, so the security group change marks `orders-db-sg`, not `orders-db`. Pinned in Task 2: `matches_resource_before_service`.

---

## File structure

| File | Responsibility |
| --- | --- |
| `crates/tidemark-server/demo/checkout-outage-replay.json` | Map, health spans and alert for the demo, timed from 02:00 |
| `crates/tidemark-server/src/demo.rs` | `Replay` type; `load` returns the shifted replay |
| `crates/tidemark-server/src/api.rs` | Shared loopback Host guard |
| `crates/tidemark-server/src/api/demo.rs` | `GET /v1/demo/replay` |
| `web/src/replay.ts` | Schema, fetch, state at a time, change-to-node matching, diff lines |
| `web/src/ReplayScreen.tsx` | Banner, service map, then and now, time slider |
| `web/src/App.tsx`, `web/src/ChangesScreen.tsx` | "Replay from here" opens Replay at a change |

---

### Task 1: Demo replay fixture and endpoint

**Interfaces:**
- `Replay { start, end, services: [MapService], links: [[id, id]], health: [HealthSpan], alerts: [Alert] }`.
- `MapService { id, name, kind, column 0–2, row 0–3, service?, resource?, healthy }`. `healthy` is the status text when no span covers the time, such as "4 of 4 ready".
- `HealthSpan { service, from, to, status: affected | failing, text }`. `Alert { service, title, fired_at, resolved_at? }`.
- `demo::load(store, redactor, now) -> anyhow::Result<Replay>` stores the changes and returns the replay, both shifted from one `now`.
- `AppState.demo: Option<Arc<Replay>>`. `/healthz` reports `demo` as before.
- `GET /v1/demo/replay`: 200 with the replay, or 404 `{"error": "there is no replay without recorded health yet; start the server with --demo to see the sample incident"}`.

- [ ] Tests: `replay_window_matches_demo_changes`, `replay_fixture_refers_only_to_known_services`, `health_spans_sit_inside_the_window`, `replay_is_404_without_demo`, `replay_is_served_with_demo`.
- [ ] Commit `feat(server): serve the demo replay at /v1/demo/replay`.

### Task 2: Replay data module

**Interfaces** in `web/src/replay.ts`:
- `fetchReplay(signal)`: loads the replay, then the changes from `start` to `end`. States: loading, loaded, unavailable (404, with the server's words), failed.
- `statusAt(replay, serviceId, t) -> { status: 'healthy' | 'affected' | 'failing'; text }`.
- `alertAt(replay, t)`: the alert firing at `t`, if any.
- `nodeFor(replay, change)`: the node whose `resource` equals the change's target name, else the node whose `service` equals the change's service and has no `resource`.
- `diffLines(diff)`: JSON Patch to `- path: old` and `+ path: new` lines. `test` gives the old value of the `replace` after it.

- [ ] Tests in `replay.test.ts`: `status_spans_include_from_and_exclude_to`, `alert_is_active_until_resolved`, `matches_resource_before_service`, `diff_lines_show_old_and_new_values`.
- [ ] Commit with Task 3.

### Task 3: Replay screen

- **Banner:** the firing alert's title in red with "Alert fired at HH:MM"; otherwise the unhealthy services named in amber; otherwise "All services are healthy".
- **Service map:** "Outside the cluster" and "Kubernetes" columns, nodes placed on a 3 by 4 grid, links drawn between them. Each node shows its name and its status text at the slider's time, in red or amber when not healthy. A node with a change in the last 3 minutes shows its status in teal, with the change's summary as its tooltip; summaries are too long for a node. Clicking selects it.
- **Then and now:** for the selected node, its status at the slider's time and at the end of the window, then the latest change on it up to the slider's time: summary, diff lines, actor and time.
- **Time slider:** Play and Pause (6 incident seconds per 100 ms, so the 30 minutes play in 30 seconds, as in the mock), the clock, a range input with `aria-valuetext` set to the clock, one marker button per change set and per alert, and a lane per service with health spans. Everything after the playhead is shaded.

- [ ] Tests in `App.test.tsx`: the map shows nodes from the replay; moving the slider into the outage shows "Port 5432 closed" and the alert banner; clicking a change marker selects its node and shows its diff; without `--demo` the screen shows the server's words.
- [ ] Run `just web-check`, commit `feat(web): add the replay screen`.

### Task 4: Replay from here, docs

- [ ] An expanded change set on the Changes screen has "Replay from here", which opens Replay at that change with its node selected.
- [ ] README API table, CHANGELOG, roadmap.
- [ ] Run `just check`, check the screen in a browser, commit `docs: describe the replay screen`.
