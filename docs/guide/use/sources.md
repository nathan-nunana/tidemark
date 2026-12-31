# Sources

Sources lists where changes come from, whether each source says who made a change, and how long its changes are kept. Look here first when a change you expected is missing or its actor is `unknown`.

| Column | What it says |
| --- | --- |
| Source | A cluster, an AWS account, or a webhook source such as GitLab |
| Names who | **Yes**, **No**, **Sometimes** or **Not reported**, with how the actor is found |
| Last event | When its newest change happened, or "None yet" |
| Kept for | Days before its changes are deleted, from `retentionDays` or `sourceRetention` in the chart |

What **Names who** means for each source:

- **Kubernetes**: **Yes** when the agent reads the audit log, from CloudWatch Logs or a webhook. **No** when it reads none, so every actor is `unknown`. **Not reported** until the agent's first heartbeat says which.
- **AWS account**: **Yes**, the caller's ARN from CloudTrail.
- **GitLab** and **GitHub**: **Yes**, the user in each webhook.
- **Terraform**: **Sometimes**, the user CI sends with each apply, or `unknown`.
- **Argo CD**: **Sometimes**, who started the sync, `argocd` when automated, or `unknown`.
- **Flux**: **No**, always `flux`.
- **Helm**: **No**, a release records no one.

Terraform, Argo CD, Flux and Helm appear once they have sent a change. GitLab and GitHub appear once they are set up.

## Warnings under a cluster

- "No agent heartbeat, so changes may be missing", in amber: the server has changes from this cluster but no heartbeat on record from its agent, so it can't tell whether anything is still watching.
- "Agent offline since 14:02", in red: no heartbeat for more than 2 minutes. Changes made while it is offline may be missing, or found late when it comes back. See [Troubleshooting](../troubleshooting.md).
- "Agent can also write deployments in shop. It only needs to read; remove these from its service account.", in amber: the agent asked the API server what it may do at startup and found more than reading. You see a namespace only if your teams cover it.
