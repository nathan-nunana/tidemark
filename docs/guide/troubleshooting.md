# Troubleshooting

| What you see | What to look at |
| --- | --- |
| A cluster's row says "Agent offline since …" | The agent's log: `kubectl -n tidemark logs deployment/tidemark-agent`. It retries until the server answers, and says why each try failed . A connection that times out can be the chart's NetworkPolicy: check `serverUrl`'s port, and that your API server listens on 443 or 6443 |
| `helm install` or `helm upgrade` of the agent times out waiting | The agent isn't ready until the server accepts its heartbeat. Its log, `kubectl -n tidemark logs deployment/tidemark-agent`, says whether it refused `serverUrl`, couldn't reach the server, or was refused its token |
| A cluster says **No** under "Names who" | `auditLogGroup` is unset. With it set and actors still `unknown`, look for "could not read audit events" in the agent's log, which gives AWS's reason, and check the cluster's audit log type is on |
| A cluster's row lists permissions the agent can also use | A ClusterRoleBinding gives its service account more than the chart does. `kubectl auth can-i --list --as=system:serviceaccount:tidemark:tidemark-agent` shows what it has |
| The server can't reach its database or provider | The server's NetworkPolicy allows out only DNS and the ports in `networkPolicy.egressPorts`, 443 and 5432 by default |
| No CloudTrail changes | The server's log, for queue errors. Messages that fail 5 times land in the dead-letter queue, whose URL the Terraform module outputs |
| An agent's calls answer that Tidemark refused the token | The token's SHA-256 isn't under `agents` in the server's teams file, or the server hasn't been upgraded with that file. Hash the token with no trailing newline |
| A signed-in user sees nothing | They are in no team. Check the groups your provider sends against the teams file. Admins can read who asked for what at `GET /v1/audit` |
