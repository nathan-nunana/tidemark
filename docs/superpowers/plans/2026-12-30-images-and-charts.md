# Slice 7a: images and Helm charts

## Decisions

- **Two images** from one `Dockerfile`: `--target server` and `--target
  agent`, each one binary on `distroless/cc` as `nonroot`. The server image
  builds the web UI first and embeds it.
- **Publishing.** A `vX.Y.Z` tag pushes `ghcr.io/<owner>/tidemark` and
  `tidemark-agent` as `X.Y.Z`, after every other job passes. Pull requests
  build both images through the Helm test, without pushing.
- **Two charts** in `deploy/helm`: `tidemark` (a one-replica StatefulSet,
  since SQLite has one writer, with a volume for the database) and
  `tidemark-agent` (one replica per cluster, with the read-only RBAC that
  used to live in `deploy/kubernetes/agent.yaml`). Tokens come from Secrets
  the user creates; the charts never take them as values.
- **Intake listener.** Without OIDC the read API stays on loopback, so agents
  in a cluster couldn't reach `/v1/events`. `--webhook-listen` becomes
  `--intake-listen` and serves agent ingest, actors and heartbeats next to
  GitLab webhooks, plus `/healthz` for probes. Nothing on it reads changes.
  Without OIDC the UI is reached with `kubectl port-forward`.
- **Test.** `scripts/helm-test.sh` builds both images, loads them into kind,
  installs both charts, and checks that a Deployment change reaches the
  server and the Sources list shows the cluster online. CI runs it.

## Tasks

1. Server: `--intake-listen` with agent routes and `/healthz`.
2. `Dockerfile` and `.dockerignore`.
3. Charts, and `just helm-check` in `just check`.
4. `scripts/helm-test.sh`, `just helm-test`, and the kind test taking RBAC
   from the chart.
5. CI: Helm job, and image publishing on tags.
6. Docs: README, design doc, CHANGELOG, roadmap.
