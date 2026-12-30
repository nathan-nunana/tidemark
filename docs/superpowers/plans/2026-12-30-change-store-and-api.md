# Change store and API Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Store change events in SQLite, group them into change sets, and expose ingest and query endpoints, so that agents can push changes and the UI can read them.

**Architecture:** `tidemark-core` gains the wire type agents send (`IncomingChange`) and a `Redactor`. `tidemark-server` gains a `Store` over a sqlx SQLite pool, `POST /v1/events` (bearer token), `GET /v1/changes`, `GET /v1/changes/{id}`, and an hourly retention task. The server owns `id`, `observed_at` and `change_set_id`; agents never set them.

**Tech Stack:** Rust 2024, axum 0.8, sqlx 0.9 (SQLite, runtime queries only, no compile-time macros), regex 1, subtle 2, humantime 2, ulid 3, time 0.3.

**Spec:** `docs/design.md` (Requirements, Data model, Security, permissions and redaction). Roadmap slice: `docs/roadmap.md`, v0.1 slice 1.

## Global Constraints

- Follow `CLAUDE.md`. `just check` passes with zero warnings at the end of every task.
- Secret values are never read or stored. Tokens are masked before storage in env values, diffs and summaries.
- Store 90 days of changes by default.
- Events join one change set when they share a revision (commit SHA, image digest, pipeline ID or Argo CD revision). Never merge on looks alone.
- Timestamps are UTC on the wire (RFC 3339) and stored as INTEGER Unix milliseconds. Keep SQL portable to Postgres: no SQLite-only functions, no JSON1.
- Don't use `sqlx::query!` macros, so the build needs no `DATABASE_URL`.
- Error messages say what happened and what to do next. Logs never contain tokens or request bodies.
- Commit scopes: `core`, `server`, `docs`. No co-author trailers.

## Review Focus

1. **An agent retries and resends a batch.** Each event is stored once. Duplicates are found by `(source, raw_ref)` and counted, not rejected. Pinned in Task 3: `ingest_is_idempotent_on_source_and_raw_ref`.
2. **An event arrives late.** It sorts by `occurred_at`, not arrival, and still joins its change set. Pinned in Task 3: `late_event_joins_existing_change_set` and Task 4: `changes_sort_by_occurred_at_not_arrival`.
3. **A token sits inside a nested diff value or a URL.** It is masked before storage. Pinned in Task 2: `redacts_nested_diff_strings` and `redacts_tokens_in_link_query`.
4. **A batch has one bad event in it.** Nothing from the batch is stored, and the response names the problem. Pinned in Task 3: `failed_batch_stores_nothing` and Task 5: `rejects_empty_and_oversized_batches`.
5. **A timestamp arrives with a non-UTC offset.** It is stored and returned as the same instant in UTC. Pinned in Task 1: `normalises_occurred_at_to_utc`.

---

## File structure

| File | Responsibility |
| --- | --- |
| `crates/tidemark-core/src/incoming.rs` | `IncomingChange`, the body agents post, and `ChangeEvent::from_incoming` |
| `crates/tidemark-core/src/redact.rs` | `Redactor`: built-in token patterns, applied to an `IncomingChange` |
| `crates/tidemark-server/migrations/0001_change_events.sql` | The `change_events` table and indexes |
| `crates/tidemark-server/src/store.rs` | `Store`: connect and migrate, ingest with dedupe and grouping, query, retention delete |
| `crates/tidemark-server/src/api.rs` | `ApiError` and the `/v1` routes; handlers in submodules |
| `crates/tidemark-server/src/api/ingest.rs` | `POST /v1/events` |
| `crates/tidemark-server/src/api/changes.rs` | `GET /v1/changes`, `GET /v1/changes/{id}` |
| `crates/tidemark-server/src/app.rs` | `AppState`, `router(state)` |
| `crates/tidemark-server/src/main.rs` | Flags, startup, retention task |

---

### Task 1: Incoming change type

**Files:**
- Create: `crates/tidemark-core/src/incoming.rs`
- Modify: `crates/tidemark-core/src/lib.rs` (add `mod incoming; pub use incoming::IncomingChange;`)

**Interfaces:**
- Produces: `pub struct IncomingChange` with exactly the `ChangeEvent` fields minus `id`, `observed_at` and `change_set_id`. It has the same serde attributes and derives `Debug, Clone, PartialEq, Serialize, Deserialize`. All fields are `pub`.
- Produces: `impl ChangeEvent { pub fn from_incoming(incoming: IncomingChange, id: Ulid, observed_at: OffsetDateTime, change_set_id: Ulid) -> Self }`. It converts `occurred_at` and `observed_at` to UTC.

- [ ] **Step 1: Write the failing tests** in `incoming.rs`:
  - `deserialises_agent_payload`: parse a JSON object with `occurred_at`, `source: "kubernetes"`, `kind: "deploy"`, `action`, `actor: "unknown"`, `target: {"cluster": "prod-eu-1", "namespace": "shop"}`, `summary`, `risk: 40` and `raw_ref`. Assert the fields, and that `diff` is `None` and `links` is empty.
  - `normalises_occurred_at_to_utc`: an incoming `occurred_at` of `2026-12-30T03:14:07+01:00` becomes a `ChangeEvent` whose JSON `occurred_at` is `"2026-12-30T02:14:07Z"`.
  - `rejects_unknown_fields`: a payload with `"change_set_id"` fails to parse, because agents must not set server fields. Use `#[serde(deny_unknown_fields)]`.
- [ ] **Step 2:** Run `cargo test -p tidemark-core incoming`. Expected: fails to compile (`IncomingChange` not found).
- [ ] **Step 3:** Implement `IncomingChange` and `from_incoming`.
- [ ] **Step 4:** Run `cargo test -p tidemark-core`. Expected: all pass.
- [ ] **Step 5:** Run `just rust-check`, then commit `feat(core): add incoming change type for agents`.

### Task 2: Redactor

**Files:**
- Create: `crates/tidemark-core/src/redact.rs`
- Modify: `crates/tidemark-core/src/lib.rs`, `crates/tidemark-core/Cargo.toml` (add `regex = "1.13.2"` through `[workspace.dependencies]`)

**Interfaces:**
- Consumes: `IncomingChange` (Task 1).
- Produces: `pub struct Redactor`, `pub const REDACTED: &str = "[redacted]"`, `Redactor::builtin() -> Self`, `fn redact_str<'a>(&self, s: &'a str) -> Cow<'a, str>`, and `fn redact(&self, change: &mut IncomingChange)`. `redact` covers `summary`, every string inside `diff` at any depth (object keys stay as they are), and `links`.

Built-in patterns, in this order:

| Name | Pattern |
| --- | --- |
| AWS access key | `\b(AKIA\|ASIA)[0-9A-Z]{16}\b` |
| GitLab token | `\bglpat-[0-9A-Za-z_-]{20,}` |
| GitHub token | `\bgh[pousr]_[A-Za-z0-9]{36,}` |
| Slack token | `\bxox[abprs]-[0-9A-Za-z-]{10,}` |
| JWT | `\beyJ[0-9A-Za-z_-]+\.eyJ[0-9A-Za-z_-]+\.[0-9A-Za-z_-]+` |
| Assigned secret | `(?i)(password\|passwd\|secret\|token\|api[_-]?key)(\s*[:=]\s*)[^\s&]+` (replace the value only, keeping `$1$2`). No leading `\b`: in `DB_PASSWORD` the `_` is a word character |
| URL credentials | `://[^/\s:@]+:[^/\s@]+@` (replace with `://[redacted]@`) |

The assigned-secret value stops at `&`, so it also covers query strings such as `?token=abc&page=2`.

- [ ] **Step 1: Write the failing tests:**
  - `redacts_each_builtin_pattern`: a table of one input and expected output per row above. For example, `"key AKIAABCDEFGHIJKLMNOP used"` becomes `"key [redacted] used"`, and `"DB_PASSWORD=hunter2"` becomes `"DB_PASSWORD=[redacted]"`.
  - `leaves_ordinary_text_alone`: `"image web:1.42 → web:1.43"` is unchanged and returns `Cow::Borrowed`.
  - `redacts_nested_diff_strings`: the diff `{"spec":{"env":[{"name":"API_KEY","value":"token: s3cr3t"}]}}` has its `value` masked, and the key `"name"` and the value `"API_KEY"` stay unchanged.
  - `redacts_tokens_in_link_query`: the link `https://ci.example.com/run?token=abc123` becomes `https://ci.example.com/run?token=[redacted]`.
- [ ] **Step 2:** Run `cargo test -p tidemark-core redact`. Expected: fails to compile.
- [ ] **Step 3:** Implement. Build the patterns once in `builtin()`; the server holds one `Redactor` in an `Arc`.
- [ ] **Step 4:** Run `cargo test -p tidemark-core`. Expected: all pass.
- [ ] **Step 5:** Run `just rust-check`, then commit `feat(core): mask tokens in incoming changes`.

### Task 3: Store, ingest and change sets

**Files:**
- Create: `crates/tidemark-server/migrations/0001_change_events.sql`, `crates/tidemark-server/src/store.rs`
- Modify: `crates/tidemark-server/Cargo.toml` (add `sqlx = { version = "0.9.1", default-features = false, features = ["runtime-tokio", "sqlite", "migrate"] }`, `tidemark-core`, `time`, `ulid`, `serde_json`), `crates/tidemark-server/src/main.rs` (`mod store;`)

**Interfaces:**
- Consumes: `IncomingChange` and `ChangeEvent::from_incoming` (Task 1).
- Produces: `#[derive(Clone)] pub struct Store`. `Store::connect(url: &str) -> anyhow::Result<Self>` runs `sqlx::migrate!()` and uses one connection when `url` is `sqlite::memory:`. `Store::ingest(&self, changes: Vec<IncomingChange>, observed_at: OffsetDateTime) -> Result<IngestOutcome, IngestError>`. `#[derive(Debug, PartialEq, Eq, Serialize)] pub struct IngestOutcome { pub accepted: usize, pub duplicates: usize }`. `#[derive(Debug, thiserror::Error)] pub enum IngestError { #[error("{0}")] Invalid(String), #[error(transparent)] Database(#[from] sqlx::Error) }`. Add `thiserror = "2.0.27"` through `[workspace.dependencies]`.

Table `change_events`:

| Column | Type | Notes |
| --- | --- | --- |
| `id` | TEXT primary key | ULID string |
| `occurred_at`, `observed_at` | INTEGER not null | Unix milliseconds, UTC |
| `source`, `kind`, `action`, `actor`, `summary`, `raw_ref` | TEXT not null | Enums stored as their serde names |
| `cluster`, `namespace`, `resource_type`, `name`, `aws_account`, `region`, `arn`, `service`, `revision` | TEXT, nullable | |
| `diff`, `links` | TEXT, nullable | JSON text |
| `risk` | INTEGER not null | |
| `change_set_id` | TEXT not null | |

Add a unique index on `(source, raw_ref)` and indexes on `occurred_at`, `service`, `revision` and `change_set_id`.

Ingest runs in one transaction. For each change: if `(source, raw_ref)` already exists, count it as a duplicate. Otherwise, take the `change_set_id` of any stored row with the same non-null `revision`, or make a new ULID, then insert. Rows inserted earlier in the same transaction count as stored.

- [ ] **Step 1: Write the failing tests** (in `store.rs`, `#[tokio::test]`, `Store::connect("sqlite::memory:")`):
  - `ingest_is_idempotent_on_source_and_raw_ref`: ingesting the same change twice gives `IngestOutcome { accepted: 1, duplicates: 0 }`, then `{ accepted: 0, duplicates: 1 }`.
  - `same_revision_shares_change_set`: GitLab and Kubernetes changes with `revision: Some("a1b2c3")` get the same `change_set_id`. A change with `revision: None` gets its own.
  - `late_event_joins_existing_change_set`: ingest a change at `observed_at` T, then a change with the same revision at T+10 minutes but an earlier `occurred_at`. Both share a change set.
  - `failed_batch_stores_nothing`: a batch whose second change has a `summary` over 4096 bytes returns `IngestError::Invalid` whose message is `"change 2: summary is longer than 4096 bytes"`, and the store holds zero rows. Check the length in `ingest` before writing anything.
- [ ] **Step 2:** Run `cargo test -p tidemark-server store`. Expected: fails to compile.
- [ ] **Step 3:** Write the migration and implement `connect` and `ingest`. Add a private `fn row_to_event(row: SqliteRow) -> anyhow::Result<ChangeEvent>`, which Task 4 uses.
- [ ] **Step 4:** Run `cargo test -p tidemark-server`. Expected: all pass.
- [ ] **Step 5:** Run `just rust-check`, then commit `feat(server): store changes and group them by revision`.

### Task 4: Queries and retention

**Files:**
- Modify: `crates/tidemark-server/src/store.rs`

**Interfaces:**
- Produces: `#[derive(Debug, Clone)] pub struct ChangeQuery { pub since: OffsetDateTime, pub until: OffsetDateTime, pub source: Option<Source>, pub cluster: Option<String>, pub namespace: Option<String>, pub service: Option<String>, pub aws_account: Option<String>, pub resource: Option<String>, pub actor: Option<String>, pub limit: u32 }`.
- Produces: `Store::changes(&self, q: &ChangeQuery) -> anyhow::Result<Vec<ChangeEvent>>`, sorted by `occurred_at` descending then `id`, with `since <= occurred_at < until`. `resource` matches `name` or `arn` exactly. Also `Store::change(&self, id: Ulid) -> anyhow::Result<Option<ChangeEvent>>` and `Store::delete_older_than(&self, cutoff: OffsetDateTime) -> anyhow::Result<u64>`, which compares against `occurred_at`.

- [ ] **Step 1: Write the failing tests:**
  - `filters_by_each_field`: ingest 4 changes that differ in service, namespace, AWS account and actor. Each single-field query returns exactly the matching one.
  - `changes_sort_by_occurred_at_not_arrival`: a change ingested later with an earlier `occurred_at` comes after the newer one.
  - `respects_time_window_and_limit`: `until` is exclusive, and `limit: 2` returns the 2 newest.
  - `round_trips_every_field`: a change with every optional field set comes back equal to `ChangeEvent::from_incoming` of the same input.
  - `deletes_only_changes_older_than_cutoff`: returns the count deleted, and newer rows stay.
- [ ] **Step 2:** Run `cargo test -p tidemark-server store`. Expected: fails to compile.
- [ ] **Step 3:** Implement with `sqlx::QueryBuilder<Sqlite>`, pushing one `AND col = ?` per `Some` filter.
- [ ] **Step 4:** Run `cargo test -p tidemark-server`. Expected: all pass.
- [ ] **Step 5:** Run `just rust-check`, then commit `feat(server): query changes by time, source and target`.

### Task 5: Ingest endpoint

**Files:**
- Create: `crates/tidemark-server/src/api.rs`, `crates/tidemark-server/src/api/ingest.rs`
- Modify: `crates/tidemark-server/src/app.rs`, `crates/tidemark-server/src/main.rs`, `crates/tidemark-server/Cargo.toml` (add `subtle = "2.6.1"`)

**Interfaces:**
- Consumes: `Store::ingest`, `IngestOutcome` and `IngestError` (Task 3), and `Redactor` (Task 2).
- Produces: `#[derive(Clone)] pub struct AppState { pub store: Store, pub redactor: Arc<Redactor>, pub ingest_token: Option<Arc<str>> }`, `pub fn router(state: AppState) -> Router` (keeps `/healthz`), and `pub struct ApiError { status: StatusCode, message: String }`. `ApiError` implements `IntoResponse` as `{"error": message}`, with `ApiError::bad_request(msg)`, `ApiError::not_found(msg)`, and `From<anyhow::Error>`. The `From` conversion logs the error with `tracing::error!` and returns 500 `"internal error; check the server logs"`.

Endpoint `POST /v1/events`:

| Condition | Response |
| --- | --- |
| `ingest_token` is `None` | 503 `ingest is disabled; start the server with --ingest-token or TIDEMARK_INGEST_TOKEN` |
| Missing or wrong `Authorization: Bearer` | 401 `missing or wrong ingest token` (compare with `subtle::ConstantTimeEq`) |
| Body over 5 MiB | 413 (`DefaultBodyLimit::max(5 * 1024 * 1024)` on this route) |
| 0 or more than 1000 changes | 400 `a batch holds 1 to 1000 changes, got {n}` |
| `IngestError::Invalid` | 400 with its message |
| OK | 202 `{"accepted": n, "duplicates": m}` |

Redact each change before calling `ingest`, and pass `OffsetDateTime::now_utc()` as `observed_at`. Map `IngestError::Invalid` to 400 and `IngestError::Database` to 500.

- [ ] **Step 1: Write the failing tests** (`tower::ServiceExt::oneshot`, in-memory store):
  - `ingest_requires_token`: covers the 503, 401 (no header) and 401 (wrong token) cases.
  - `ingest_accepts_and_counts_duplicates`: posting the same batch twice gives 202 `{"accepted":1,"duplicates":0}`, then `{"accepted":0,"duplicates":1}`.
  - `ingest_redacts_before_storage`: post a summary containing `glpat-aaaaaaaaaaaaaaaaaaaa`. The stored change's summary contains `[redacted]` and not `glpat-`.
  - `rejects_empty_and_oversized_batches`: `[]` gives 400 with `got 0`, and 1001 changes give 400 with `got 1001`.
- [ ] **Step 2:** Run `cargo test -p tidemark-server api`. Expected: fails to compile.
- [ ] **Step 3:** Implement. Update the healthz test to build state with an in-memory store.
- [ ] **Step 4:** Run `cargo test -p tidemark-server`. Expected: all pass.
- [ ] **Step 5:** Run `just rust-check`, then commit `feat(server): accept change batches from agents`.

### Task 6: Query endpoints

**Files:**
- Create: `crates/tidemark-server/src/api/changes.rs`
- Modify: `crates/tidemark-server/src/api.rs`, `crates/tidemark-server/Cargo.toml` (add `humantime = "2.4.0"`)

**Interfaces:**
- Consumes: `ChangeQuery`, `Store::changes` and `Store::change` (Task 4), and `ApiError` (Task 5).
- Produces: `GET /v1/changes` and `GET /v1/changes/{id}`.

Query parameters for `GET /v1/changes`:

| Parameter | Behaviour |
| --- | --- |
| `since` | Default `2h`. Accepts a humantime duration before now, or an RFC 3339 time. Otherwise 400 `since must be a duration such as 2h or an RFC 3339 time` |
| `until` | Default now. RFC 3339 only |
| `source`, `cluster`, `namespace`, `service`, `aws_account`, `resource`, `actor` | Exact match |
| `limit` | Default 200. 400 if it is 0 or over 1000 |

The response is `{"changes": [ChangeEvent, ...]}`. `GET /v1/changes/{id}` returns the event, 404 `no change with id {id}`, or 400 `{id} is not a valid change id`.

- [ ] **Step 1: Write the failing tests:**
  - `lists_recent_changes_for_service`: ingest through `Store`, then `GET /v1/changes?service=checkout&since=1h` returns only checkout's changes.
  - `accepts_rfc3339_since`: `since=2026-12-30T02:00:00Z` works.
  - `rejects_bad_since_and_limit`: `since=yesterday` gives 400 with the message above, and `limit=0` and `limit=1001` give 400.
  - `gets_one_change_or_404`: covers 200, 404 for an unknown ULID, and 400 for `not-a-ulid`.
- [ ] **Step 2:** Run `cargo test -p tidemark-server changes`. Expected: fails to compile.
- [ ] **Step 3:** Implement. Parse parameters into a `#[derive(Deserialize)] struct ListParams` with `Option<String>` fields, then convert it to `ChangeQuery` in one function that returns `Result<ChangeQuery, ApiError>`.
- [ ] **Step 4:** Run `cargo test -p tidemark-server`. Expected: all pass.
- [ ] **Step 5:** Run `just rust-check`, then commit `feat(server): serve changes over the v1 api`.

### Task 7: Startup flags, retention and docs

**Files:**
- Modify: `crates/tidemark-server/src/main.rs`, `README.md`, `CHANGELOG.md`, `.gitignore` (already ignores `*.db`)

**Interfaces:**
- Consumes: `Store::connect` and `Store::delete_older_than` (Tasks 3 and 4), and `AppState` and `router` (Task 5).

New flags:

| Flag | Environment variable | Default |
| --- | --- | --- |
| `--database-url` | `TIDEMARK_DATABASE_URL` | `sqlite://tidemark.db?mode=rwc` |
| `--ingest-token` | `TIDEMARK_INGEST_TOKEN` | None. Mark it `hide_env_values = true`, and implement `Debug` for `Args` by hand so the token prints as `Some("***")` |
| `--retention-days` | `TIDEMARK_RETENTION_DAYS` | `90`, a `u16` of at least 1 |

Spawn a task that calls `delete_older_than(now - retention)` at startup and then every hour, and logs `deleted` at info when the count is above 0. If `connect` fails, exit with `could not open the database at {url}; check --database-url or TIDEMARK_DATABASE_URL`.

- [ ] **Step 1: Write the failing test** in `main.rs`: `args_debug_hides_ingest_token` parses `["tidemark", "--ingest-token", "abc"]` and asserts `format!("{args:?}")` does not contain `abc`.
- [ ] **Step 2:** Run `cargo test -p tidemark-server args`. Expected: fails to compile.
- [ ] **Step 3:** Implement the flags, store startup and retention task.
- [ ] **Step 4:** Smoke test by hand:
  - Start the server with `cargo run -p tidemark-server -- --ingest-token dev --database-url sqlite::memory:`.
  - Run `curl -s -XPOST localhost:7800/v1/events -H 'Authorization: Bearer dev' -H 'content-type: application/json' -d @<one-change-batch.json>`. Expected: `{"accepted":1,"duplicates":0}`.
  - Run `curl -s 'localhost:7800/v1/changes?since=24h'`. Expected: it returns that change.
- [ ] **Step 5:** Update the README layout table and flags, and add the three endpoints to the changelog under Unreleased.
- [ ] **Step 6:** Run `just check`, then commit `feat(server): open the store on startup and expire old changes`, and then `docs: describe the v1 api and server flags`.

---

## Not in this slice

These are deliberate, and each one has a slice in the roadmap:

- Read authentication: slice 6. The server stays bound to `127.0.0.1` until then.
- Team-specific redaction rules: slice 6.
- Per-source retention: slice 6.
- "Possibly related" labels: slice 2, in the Changes screen.
- HMAC of ConfigMap values: slice 3, in the agent, because only the agent sees the raw values.
