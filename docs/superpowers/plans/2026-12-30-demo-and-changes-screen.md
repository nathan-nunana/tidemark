# Demo incident and Changes screen Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `tidemark --demo` starts with the checkout outage from the product mock already stored, serves the web UI from the binary, and the Changes screen lists the demo's change sets.

**Architecture:** The demo's 10 changes are a JSON fixture compiled into the server. `--demo` opens an in-memory store, so demo data never mixes with real data, and loads the fixture through the same redaction and `Store::ingest` path agents use, with times shifted so the 30-minute incident ends when the server starts. The web build in `web/dist` is embedded with `rust-embed` and served at `/`. The Changes screen reads `GET /v1/changes` and groups events by `change_set_id` in the browser.

**Tech Stack:** Rust 2024, axum 0.8, rust-embed 8, React 19, zod 4, Tailwind 4, vitest.

**Spec:** `docs/design.md` (Requirements 3 and 8, Product design). Roadmap slice: `docs/roadmap.md`, v0.1 slice 2, first half. The Replay screen and the `GET /v1/demo/replay` endpoint for its service map and health timeline follow in the second half, with their own plan.

## Global Constraints

- Follow `CLAUDE.md`. `just check` passes with zero warnings at the end of every task.
- Demo data goes through redaction and `Store::ingest`, so it is stored exactly as agent data would be.
- The fixture follows the change-set rule: events join only on a shared revision. Nothing is grouped on looks.
- Actors are real-looking but fictional: `example.com` addresses and AWS's documentation account `111122223333`.
- UI: teal is the only accent. "Outside CI" is amber and always written out.
- Commit scopes: `server`, `web`, `docs`. No co-author trailers.

## Review Focus

1. **The demo is visible with the default query.** `GET /v1/changes` defaults to the last 2 hours, so the incident must end at startup, not at a fixed date. Pinned in Task 1: `demo_incident_ends_at_start`.
2. **The late CloudTrail event stays late.** The security group change happened at 02:11 and arrived at 02:17. Pinned in Task 1: `demo_keeps_late_arrival`.
3. **Change sets come from revisions.** 10 events become 6 change sets. Pinned in Task 1: `demo_has_ten_events_in_six_change_sets`.
4. **A binary built before the UI still starts.** `/` answers with how to build the UI instead of failing to compile or serving nothing. Pinned in Task 2: `missing_ui_explains_how_to_build_it`.
5. **"Outside CI" is a rule anyone can check:** the change set has no revision and its actor is a named person or role, not `unknown` and not a `system:` service account. Pinned in Task 3: `marks_outside_ci_only_for_named_people_without_a_revision`.

---

## File structure

| File | Responsibility |
| --- | --- |
| `crates/tidemark-server/demo/checkout-outage.json` | The 10 demo changes, timed from 02:00 to 02:30 |
| `crates/tidemark-server/src/demo.rs` | Parse the fixture, shift its times, redact and ingest it |
| `crates/tidemark-server/src/ui.rs` | Serve the embedded `web/dist` |
| `crates/tidemark-server/src/main.rs` | `--demo` flag |
| `web/src/changes.ts` | Fetch `/v1/changes`, group into change sets, the "Outside CI" rule |
| `web/src/ChangesScreen.tsx` | The Changes screen |
| `web/src/App.tsx` | Show the Changes screen; demo label in the header |

---

### Task 1: Demo fixture and `--demo`

**Files:** create `demo/checkout-outage.json`, `src/demo.rs`; modify `src/main.rs`.

**Interfaces:**
- Fixture: a JSON array of `{"received_at"?: RFC 3339, "change": IncomingChange}`. `received_at` defaults to 5 seconds after `occurred_at`. Times sit between `2026-12-30T02:00:00Z` and `02:30:00Z`.
- `pub async fn load(store: &Store, redactor: &Redactor, now: OffsetDateTime) -> anyhow::Result<usize>`: shifts every time by `now - 30 min - 02:00`, redacts, and ingests each change with its own `observed_at`. Returns how many were stored.
- `--demo` (`TIDEMARK_DEMO`) conflicts with `--database-url` and opens `sqlite::memory:`.

The 10 events, matching the mock's Changes screen:

| Time | Source | Change set |
| --- | --- | --- |
| 02:02, 02:04, 02:05, 02:06 | GitLab merge, GitLab pipeline, Argo CD sync, Kubernetes rollout | payments 1.43, revision = commit SHA |
| 02:06, 02:07 | Terraform apply, CloudTrail `PutBucketLifecycle` | revision = pipeline `9113`; the CloudTrail role session is named after the pipeline |
| 02:09 | Kubernetes HPA web 3 → 5, by the HPA service account | alone |
| 02:11, received 02:17 | CloudTrail `RevokeSecurityGroupIngress` tcp 5432 by `platform-admin` | alone |
| 02:12 | Kubernetes ConfigMap `search-config` `cache_ttl` 60s → 120s, by a developer | alone |
| 02:24 | CloudTrail `AuthorizeSecurityGroupIngress` tcp 5432 by `platform-admin` | alone |

- [ ] Tests in `demo.rs`: `demo_has_ten_events_in_six_change_sets`, `demo_incident_ends_at_start` (latest `occurred_at` is `now - 6 min`, the earliest `now - 28 min`), `demo_keeps_late_arrival` (the revoke event's delay is 6 minutes), `loading_twice_stores_nothing_new`. In `main.rs`: `demo_conflicts_with_database_url`.
- [ ] Implement, run `just rust-check`, commit `feat(server): load a demo incident with --demo`.

### Task 2: Serve the web UI from the binary

**Files:** create `src/ui.rs`; modify `src/app.rs`, `Cargo.toml` files, `justfile`.

**Interfaces:**
- `#[derive(RustEmbed)] #[folder = "../../web/dist"] #[allow_missing = true]`. Debug builds read the folder at runtime; release builds embed it.
- `GET /` serves `index.html`; `GET /{*path}` serves the file with its MIME type from the extension, or 404. Hashed files under `assets/` get `Cache-Control: public, max-age=31536000, immutable`; `index.html` gets `no-cache`.
- Without `index.html`, `/` answers 503, text: "The web UI is not built into this binary. Run `just build` to build it, then start the server again."
- `just build` builds the web UI, then `cargo build --release`.

- [ ] Tests in `ui.rs`: `missing_ui_explains_how_to_build_it` (accepts 200 HTML or the 503 hint, because CI runs Rust tests before the web build), `unknown_asset_is_404`, `api_routes_win_over_ui` (`/healthz` still answers JSON).
- [ ] Implement, run `just rust-check`, commit `feat(server): serve the web ui from the binary`.

### Task 3: Changes screen

**Files:** create `web/src/changes.ts`, `web/src/changes.test.ts`, `web/src/ChangesScreen.tsx`; modify `web/src/App.tsx`, `web/src/App.test.tsx`.

**Interfaces:**
- `changeSchema`: zod over the `ChangeEvent` fields the UI uses.
- `groupChangeSets(changes): ChangeSet[]`: events sorted by `occurred_at`; sets ordered newest first by their first event. `ChangeSet = { id, title, actor, sources, outsideCi, startedAt, events }`. The title is the first event's summary.
- `isOutsideCi(events)`: no event has a revision, and every actor is set, not `unknown`, and not `system:…`.
- `isLate(event)`: received 2 or more minutes after it happened. Shown as "Received at HH:MM".
- Screen: heading "N events, M changes", source filter buttons with counts ("AWS" for CloudTrail), one row per change set that expands to its events. States: loading, error in words, and empty ("No changes in the last 2 hours").

- [ ] Tests in `changes.test.ts`: `groups_events_by_change_set`, `orders_sets_newest_first`, `marks_outside_ci_only_for_named_people_without_a_revision`, `flags_events_received_two_minutes_late`. In `App.test.tsx`: the Changes screen lists the stubbed sets, filters by source, expands a set, and says in words when the request fails.
- [ ] Implement, run `just web-check`, commit `feat(web): add the changes screen`.

### Task 4: Docs

- [ ] README: `--demo`, `just build`, the UI at `http://127.0.0.1:7800`. CHANGELOG entries. Roadmap: mark the split of slice 2.
- [ ] Run `just check`, commit `docs: describe the demo and the embedded ui`.
