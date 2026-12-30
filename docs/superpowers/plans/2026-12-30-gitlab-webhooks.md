# Slice 4b: GitLab webhooks and the rollout link

Done when a merge, its pipeline and the rollout it caused show as one change.

## Decisions

- **`Collector` trait** in core: `type Record`, `const SOURCE`, and
  `collect(&mut self, record, now) -> Vec<IncomingChange>`. Where records come
  from (a watch, a webhook) stays with the caller. The Kubernetes `Tracker`
  implements it with watch events as records, replacing `on_event`. The GitLab
  collector implements it with parsed webhook bodies.
- **Webhook-only listener.** `--webhook-listen` and `--gitlab-webhook-secret`
  each require the other. The listener serves only `POST /v1/webhooks/gitlab`, so
  it may bind beyond loopback. Reads stay on the loopback listener. The
  `X-Gitlab-Token` header is compared in constant time before the body is read.
- **What becomes a change:**
  - A merge request with action `merge`. Revisions are the merge, squash and
    last commit SHAs.
  - A pipeline that succeeded, failed or was canceled. Revisions are its SHA
    and `gitlab-pipeline:<host>/<id>`.
  - A deployment that succeeded, failed or was canceled. Its revision is the
    SHA at the end of `commit_url`, because the payload has no other full SHA.
  - Anything else is accepted and ignored.
- **Actor** is the hook's `user.username`, or `unknown` when it's missing.
- **Time.** GitLab 19.0 moved from `2016-08-12 15:23:28 UTC` to RFC 3339, so
  both formats are parsed. A missing or unreadable time falls back to when the
  hook arrived.
- **`raw_ref`** is `gitlab:<host>/<project id>/<type>/<id>[/<status>]`. The
  status is included so a retried pipeline that later succeeds is kept.
- **Rollout link in the agent.** Workload revisions are:
  - the pinned digest;
  - a `tidemark.dev/revision` annotation, read from the pod template first and
    then from the workload;
  - an image tag that is a full 40-character commit SHA, when exactly one such
    SHA appears across the containers.

## Tasks

1. Core: the `Collector` trait and `commit_sha()`. `Tracker` implements it.
2. Server: `gitlab.rs`, with tests against recorded payloads for each hook,
   timestamp formats and ignored events.
3. Server: the webhook route, its token check, flags and the second listener.
4. Agent: workload `revisions()`.
5. An end-to-end test: a merge, pipeline and agent change land in one change set.
6. Docs: the design doc's listener and trait sections, CHANGELOG, roadmap.
