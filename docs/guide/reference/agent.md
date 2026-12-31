# Agent flags

`tidemark-agent` watches one cluster and sends its changes to the server's intake. The agent chart sets these flags from its [values](charts.md), so you need them only to run the binary yourself. `tidemark-agent --help` prints the same list. It reads its cluster from the pod's service account, or from `KUBECONFIG` outside one.

| Flag | Environment variable | Meaning |
| --- | --- | --- |
| `--server-url` | `TIDEMARK_SERVER_URL` | Required. The server's intake URL. `https://`, or `http://` only to the agent's own pod or a Service in its cluster, such as `http://tidemark.tidemark.svc:7801`. Redirects aren't followed |
| `--ingest-token` | `TIDEMARK_INGEST_TOKEN` | Required. This cluster's token, whose SHA-256 the server's senders file lists under the same `--cluster` |
| `--cluster` | `TIDEMARK_CLUSTER` | Required. The name the cluster is shown under |
| `--hmac-key` | `TIDEMARK_HMAC_KEY` | Required. 32 bytes or more, such as from `openssl rand -hex 32`, for the keyed hashes of ConfigMap values. The hashes stay in the agent's memory, so a new key takes effect at its next restart without marking anything changed |
| `--audit-log-group` | `TIDEMARK_AUDIT_LOG_GROUP` | Optional. An EKS cluster's CloudWatch Logs group, such as `/aws/eks/prod/cluster`, to name who made each change. Needs the cluster's `audit` log type on, and `logs:FilterLogEvents` on the group |
| `--audit-listen` | `TIDEMARK_AUDIT_LISTEN` | Optional. An address to take audit events on over HTTPS as the API server's audit webhook, such as `0.0.0.0:7900`. Needs the three flags below. See [a cluster that isn't on EKS](../install/another-cluster.md#a-cluster-that-isnt-on-eks) |
| `--audit-token` | `TIDEMARK_AUDIT_TOKEN` | The bearer token the audit webhook sends, set as the user token in the webhook config |
| `--audit-tls-cert` | `TIDEMARK_AUDIT_TLS_CERT` | The PEM certificate chain the audit webhook serves. The webhook config's certificate authority must trust it. Read at startup |
| `--audit-tls-key` | `TIDEMARK_AUDIT_TLS_KEY` | The PEM private key for `--audit-tls-cert` |
| `--helm-namespaces` | `TIDEMARK_HELM_NAMESPACES` | Optional. Namespaces, comma separated, whose Helm releases to show values diffs for. Needs get, list and watch on Secrets there. See [Helm values diffs](../sources/helm.md) |
| `--ready-file` | `TIDEMARK_READY_FILE` | Optional. A file the agent removes at startup and writes once the server accepts its first heartbeat |
| `--check-ready <file>` | | Exits 0 if the file exists and 1 if not, then stops. The chart's readiness probe, since the image has no shell. Give it alone |

## What it watches and needs

The agent watches Deployments, StatefulSets, DaemonSets, Services, ConfigMaps, HorizontalPodAutoscalers and Nodes, plus Argo CD Applications and Flux Kustomizations when the cluster serves them, and Warning Events for health. It lists what exists at startup and sends only what changes after that, plus a heartbeat every 30 seconds.

The chart's ClusterRole grants get, list and watch on those types and on Events, and list on namespaces. It grants no access to Pods or Secrets and no writes; `helm.namespaces` adds Secret reads in the namespaces it names. At startup the agent asks the API server whether it can do more, logs a warning listing any write on what it watches or any Secret read, and reports the same in its heartbeats, which the Sources screen shows.

ConfigMap values are replaced by keyed hashes as soon as they are read, so a diff says which key changed but never shows a value. Helm values get the same treatment.
