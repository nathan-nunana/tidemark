# Kubernetes agent Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `tidemark-agent` watches a cluster, turns spec changes into `IncomingChange`s and pushes them to the server, so a rollout on a kind cluster appears on the Changes and Replay screens within seconds, with no permission on Secrets.

**Architecture:** A new `tidemark-agent` crate. One kube-rs `watcher` per resource type: Deployments, StatefulSets, DaemonSets, Services, ConfigMaps, HorizontalPodAutoscalers and Nodes. The initial list records a baseline and sends nothing; after that, each update is compared with the last known spec, and a difference becomes a change with a JSON Patch diff. ConfigMap values are replaced by HMAC-SHA256 digests before anything is compared, so values never leave the agent and are never held in memory past the read. Changes queue in a bounded buffer and are posted to `POST /v1/events` in batches, with retries and backoff. Without `--demo`, the Replay screen draws a map from the services seen in changes and says health isn't collected yet.

**Tech Stack:** Rust 2024, kube 5.3 (`client`, `runtime`, `rustls-tls`), k8s-openapi 0.29 (`v1_33`, the oldest supported), reqwest 0.13 (rustls), hmac 0.13, sha2 0.11, React 19.

**Spec:** `docs/design.md` (Collectors, Security, permissions and redaction). Roadmap: `docs/roadmap.md`, v0.1 slice 3, first of three parts. Resync with "found late" and gaps is the second part; the EKS audit log reader is the third.

## Global Constraints

- Follow `CLAUDE.md`. `just check` passes with zero warnings at the end of every task.
- The agent never asks for Secrets: the ClusterRole has get, list and watch on the seven types above and nothing else. The kind test runs the agent as that ServiceAccount.
- ConfigMap values never leave the agent. Diffs on ConfigMaps name the key and say it changed, without either value.
- The actor is `unknown` for every change until audit logs arrive in the third part.
- No write access to the cluster. The agent only reads.
- Kubernetes Events are left for the slice that adds real health, since they describe health, not spec changes.
- Commit scopes: `agent` (new), `server`, `web`, `ci`, `docs`. No co-author trailers.

## Review Focus

1. **The initial list sends nothing.** Starting the agent on a busy cluster doesn't flood the store. Pinned in Task 2: `initial_list_records_baseline_without_changes`.
2. **Status churn is not a change.** Only spec (or ConfigMap data, Service spec, Node spec) counts. Pinned in Task 2: `status_only_update_is_ignored`.
3. **ConfigMap values never appear in a diff, summary or log.** Pinned in Task 1: `configmap_diff_names_keys_without_values`.
4. **A rollout reads as one.** An image change is `deploy`, `image payments:1.42 → payments:1.43`; a replicas change alone is `scale`. Pinned in Task 1: `classifies_image_and_replica_changes`.
5. **A failed push loses nothing that fits in the buffer.** Batches are retried with backoff and resent whole; the server's dedupe on `raw_ref` makes that safe. Pinned in Task 3: `failed_batch_is_retried_whole`.

---

## File structure

| File | Responsibility |
| --- | --- |
| `crates/tidemark-agent/src/main.rs` | Flags, start the watchers and the pusher |
| `crates/tidemark-agent/src/diff.rs` | JSON Patch between two values, with `test` ops for old values |
| `crates/tidemark-agent/src/object.rs` | Per-type view of an object: which part is compared, kind, summary, service, revision |
| `crates/tidemark-agent/src/configmap.rs` | HMAC of ConfigMap values |
| `crates/tidemark-agent/src/watch.rs` | Baseline, compare, emit; one task per type |
| `crates/tidemark-agent/src/push.rs` | Bounded buffer, batching, retry with backoff |
| `deploy/kubernetes/agent.yaml` | Namespace, ServiceAccount, ClusterRole, binding and Deployment |
| `scripts/kind-test.sh` | Starts kind, the server and the agent; checks a rollout arrives |
| `.github/workflows/ci.yml` | `kind` job |
| `web/src/replay.ts`, `web/src/ReplayScreen.tsx` | Changes-only replay without `--demo` |

---

### Task 1: Diffs, object views and ConfigMap hashing

**Interfaces:**
- `diff::patch(old: &Value, new: &Value) -> Vec<Value>`: JSON Patch. Objects are compared key by key, and anything else is replaced whole. Each `replace` and `remove` is preceded by a `test` with the old value; `opaque` paths get `"value": "changed"` and no `test`.
- `object::Watched` trait over the seven k8s-openapi types: `KIND` (`Deployment`, …), `compared(&self) -> Value` (the part that counts), `change_kind(patch) -> Kind`, `summary(name, patch) -> String`, `revision(&self) -> Option<String>` (an image digest, when every container image is pinned by digest).
- `configmap::Hasher::new(key: &[u8]) -> Hasher` (32 bytes or more), `hash_values(&ConfigMap) -> Value` maps each `data` and `binaryData` key to `hmac-sha256:<hex>`.

- [ ] Tests: `patch_keeps_old_values_in_test_ops`, `patch_of_equal_values_is_empty`, `classifies_image_and_replica_changes`, `configmap_diff_names_keys_without_values`, `same_value_hashes_the_same_and_keys_differ`, `rejects_short_hmac_key`.
- [ ] Commit `feat(agent): diff kubernetes objects and hash configmap values`.

### Task 2: Watch and emit

**Interfaces:**
- `watch::Tracker<K>`: `on_event(event: watcher::Event<K>, now) -> Option<IncomingChange>`. `Init`, `InitApply` and `InitDone` fill the baseline; `Apply` compares with it; `Delete` emits a `delete` change.
- `occurred_at` is the latest `managedFields` time, or `now` when there is none. `raw_ref` is `k8s:<cluster>/<Kind>/<namespace>/<name>/<resourceVersion>`. `service` is the `app.kubernetes.io/name` label. Risk by kind: deploy 40, config 50, scale 10, network 60, infra 50.

- [ ] Tests: `initial_list_records_baseline_without_changes`, `status_only_update_is_ignored`, `image_update_emits_deploy_change`, `delete_emits_delete_change`, `occurred_at_uses_latest_managed_field_time`.
- [ ] Commit `feat(agent): watch workloads, services, configmaps, hpas and nodes`.

### Task 3: Push

**Interfaces:**
- `push::Buffer`: holds up to 10,000 changes; when full it drops the newest and counts it in a warning.
- `push::run(buffer, client)`: sends up to 500 at a time to `POST /v1/events` with the bearer token. On failure it waits 1 s, doubling up to 60 s, and resends the same batch.
- Flags: `--server-url` (`TIDEMARK_SERVER_URL`), `--ingest-token` (`TIDEMARK_INGEST_TOKEN`), `--cluster` (`TIDEMARK_CLUSTER`), `--hmac-key` (`TIDEMARK_HMAC_KEY`). Debug output hides the token and the key.

- [ ] Tests: `failed_batch_is_retried_whole`, `backoff_doubles_to_a_minute`, `full_buffer_drops_newest`, `args_debug_hides_token_and_key`.
- [ ] Commit `feat(agent): push changes to the server with retries`.

### Task 4: Manifest and kind test

- [ ] `deploy/kubernetes/agent.yaml` with the ClusterRole limited to the seven types.
- [ ] `scripts/kind-test.sh`: create a cluster, apply the manifest's RBAC, mint a ServiceAccount token, start the server and the agent with that token, create a Deployment, change its image, and wait up to 30 seconds for the change in `GET /v1/changes`. Then check `kubectl auth can-i get secrets` is `no` for the ServiceAccount.
- [ ] CI job `kind` runs the script. Commit `ci: run the agent against a kind cluster`.

### Task 5: Replay without the demo

- [ ] When `/v1/demo/replay` answers 404, the Replay screen loads the last 2 hours of changes and builds a replay from them: one node per service (or target name), AWS and Terraform changes in the first column, the rest spread over the other two, no health and no alerts. The banner says "Health isn't collected yet" with how many changes the window holds. The map grows rows to fit.
- [ ] Tests in `replay.test.ts` and `App.test.tsx`. Commit `feat(web): replay changes without the demo`.

### Task 6: Docs

- [ ] README (agent flags, manifest, kind test), CHANGELOG, roadmap (slice 3 split; Events move to the health slice), design doc (ConfigMap values never leave the agent).
- [ ] Run `just check`, commit `docs: describe the kubernetes agent`.
