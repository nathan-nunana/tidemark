# Tidemark

Tidemark shows what changed outside your Kubernetes cluster and what it broke inside. It collects changes from Kubernetes, AWS, GitLab, GitHub, Terraform, Argo CD, Flux and Helm, groups the events that belong to one change, and replays an incident on a time slider. While an alert fires, it ranks the changes most likely to have caused it. AI agents can ask the same questions through MCP.

It has three parts:

- **The server**, `tidemark`, stores changes in SQLite or Postgres, serves the web UI and the API, and takes what agents, webhooks and CI send.
- **The agent**, `tidemark-agent`, runs in each cluster you watch. It only reads, never reads Secrets unless you turn on Helm values diffs, and hashes ConfigMap and env values before they leave the cluster.
- **`tm`** reads changes and causes from a terminal, and `tm mcp` serves them to AI agents.

## Where to start

- To see what Tidemark does, follow the [Quickstart](quickstart.md). It runs the demo incident in Docker, then watches a throwaway kind cluster.
- To learn the screens, start with [Replay](use/replay.md) and [Likely causes](use/causes.md).
- To run it for your team, [install it on EKS](install/eks.md), then connect the sources you use.
- If something doesn't work, see [Troubleshooting](troubleshooting.md).

Tidemark is in early development. The [design doc](https://github.com/nathan-nunana/tidemark/blob/main/docs/design.md) has the plan, the scope and the trade-offs.
