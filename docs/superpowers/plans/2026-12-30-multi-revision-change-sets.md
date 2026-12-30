# Several revisions per change Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** One event can carry several exact revisions, so a GitLab pipeline (commit SHA and pipeline ID) and a rollout (image digest and commit SHA) can join one change set.

**Architecture:** `revision: Option<String>` becomes `revisions: Vec<String>` on `IncomingChange` and `ChangeEvent`. The store keeps one `change_sets` row per revision, as now. On ingest, an event's revisions are looked up. With none known, the event starts a new set. With one set known, it joins that set. With several, it bridges them: the oldest set (smallest ULID) absorbs the others, and their events and revision rows move to it. Events are stored with their revisions as a JSON array.

**Tech Stack:** Rust 2024, sqlx 0.9 on SQLite, React 19.

**Spec:** `docs/design.md` ("Change sets"). Roadmap: v0.1 slice 4, first of two parts.

## Decisions (user, 2026-12-30)

- Slice 4 ships in two PRs. 4a: several revisions per event and merging change sets. 4b: GitLab webhooks on a webhook-only listener, the rollout's link to its commit (a `tidemark.dev/revision` annotation or a full 40-character SHA image tag), and the `Collector` trait with GitLab as its first collector.

## Global Constraints

- Follow `CLAUDE.md`. `just check` passes with zero warnings.
- Joins stay exact: equal strings only. Revisions are prefixed by what they are where a bare value could collide: `sha256:` for image digests, `gitlab-pipeline:<host>/<id>` for pipelines; a commit is its full SHA.
- At most 8 revisions per event, none blank.
- Pre-release: `revision` is replaced, not kept alongside. The agent and server ship together.

## Review Focus

1. **An event that shares a revision with two sets merges them.** Pinned: `bridging_event_merges_change_sets`.
2. **Existing data keeps its change sets.** The migration copies `revision` into `revisions`. Pinned: `migration_keeps_existing_revisions`.
3. **Duplicates still don't create or merge sets.** Pinned by the existing idempotency tests.

## Tasks

- [ ] Core: `revisions` field, default empty, left out of JSON when empty.
- [ ] Migration `0005_revisions.sql`: add `revisions TEXT`, copy each `revision` into a one-item array, drop the old index and column.
- [ ] Store: validate count and blanks, find or merge sets, write `revisions`.
- [ ] Agent, demo fixture and web UI move to `revisions`.
- [ ] Docs: design doc data model and change sets, README, CHANGELOG, roadmap.
- [ ] `just check`; commits `feat(core): let a change carry several revisions` and `docs: ...`.
