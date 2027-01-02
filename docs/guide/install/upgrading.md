# Upgrade

Check the [changelog](https://github.com/nathan-nunana/tidemark/blob/main/CHANGELOG.md) for what each release changes before you upgrade.

## From 0.6.0 to 0.7.0

Upgrade the server, which serves the web UI. The agents don't change, and there is no migration. Replay now opens on the Timeline; links that name `view=map` still open the map. The height you dragged Replay's bottom panel to resets once.

## From 0.5.1 to 0.6.0

Upgrade the server, which serves the web UI. The agents don't change, and there is no migration. The UI takes on Grafana's palette and panel layout, so it looks different after the upgrade, but every screen keeps what it shows.

## From 0.5.0 to 0.5.1

Upgrade the server, which serves the web UI. The agents don't change, and there is no migration.

## From 0.4.8 to 0.5.0

Upgrade the server. The cluster agents don't change. The server runs a migration when it starts, which adds the table for the causes and resolutions people record. Agents stay read-only: to let one record causes through `tm mcp`, add `record: true` to its entry in the teams file, and install the new `tm` where it runs.

## From 0.4.7 to 0.4.8

Upgrade the server, which serves the web UI. The agents don't change, and there is no migration.

## From 0.4.6 to 0.4.7

Upgrade the server, which serves the web UI. The agents don't change, and there is no migration.

## From 0.4.5 to 0.4.6

Upgrade the server. The agents don't change, and there is no migration. If sign-in fails with "No matching key found" in the server's log before you upgrade, restarting the server also clears it until the provider next rotates its keys.

## From 0.4.4 to 0.4.5

Upgrade the server. The agents don't change, and there is no migration. Container alerts stored before the upgrade keep the service they were stored with; only new ones take theirs from the workload labels.

## From 0.4.3 to 0.4.4

Upgrade the server. The agents don't change. The server runs a migration when it starts, which counts every open alert as sent at that moment. To end alerts that Alertmanager or Grafana stop sending, set `alerts.staleHours` well above their repeat interval; alerts already stale end that many hours after the upgrade.

## From 0.4.2 to 0.4.3

Upgrade the server. The agents don't change. The server runs a migration when it starts, which ends each alert left firing after a newer copy of the same alert, as happens when Prometheus restarts.

## From 0.4.1 to 0.4.2

Upgrade the server and the agents, in either order. There is no migration. Alerts stored before the upgrade keep the service they were stored with; only new alerts take theirs from the workload labels.

## From 0.4.0 to 0.4.1

Upgrade the server with the new image tag. Nothing else changes: there is no migration, and 0.4.0 agents keep working with it.

## From 0.3.0 to 0.4.0

Upgrade the server before the agents. Agents now send a workload's `app.kubernetes.io/part-of` label with its health, and a 0.3.0 server refuses a report with a field it doesn't know, so a new agent's reports for labelled workloads fail until the server is upgraded.

## From 0.1.0 to 0.3.0

Check out the new tag, then upgrade the server, then each cluster's agent. Use `--reset-then-reuse-values` (Helm 3.14 or later), not `--reuse-values`: it starts from the new chart's defaults and applies the values you set before, while `--reuse-values` skips the new defaults and the server's chart fails to render. The server migrates its database when it starts, so back it up first.

```bash
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reset-then-reuse-values \
  --set image.tag="$TIDEMARK_VERSION"
helm upgrade tidemark-agent deploy/helm/tidemark-agent -n tidemark --wait --reset-then-reuse-values \
  --set image.tag="$TIDEMARK_VERSION",serverUrl=http://tidemark.tidemark.svc:7801
```

Leave out `image.tag` if you didn't set it when installing. Then check these:

- **The agent's `serverUrl`.** 0.1.0's guide set `http://tidemark.tidemark:7801`. The agent now refuses plain HTTP unless the host is its own pod or a Service named `<service>.<namespace>.svc`, so the agent upgrade above sets `serverUrl=http://tidemark.tidemark.svc:7801`. Without it the agent won't start, and the upgrade fails Helm's wait.
- **Tokens and secrets.** The server, the agent and `tm` refuse a token or webhook secret shorter than 32 bytes. Ones made with `openssl rand -hex 32`, as this guide does, are long enough.
- **One token per cluster.** The shared `ingestToken` still works, and the server warns while it is set. To give each cluster its own token, follow [Secrets](eks.md#1-secrets) and [Watch another cluster](another-cluster.md).
- **NetworkPolicies.** Both charts now install one. If your database listens on a port other than 5432, or traffic goes through a proxy, set `networkPolicy.egressPorts` or `networkPolicy.enabled=false`.
- **CloudTrail.** Run `terraform apply` on `deploy/terraform/cloudtrail` again. The rules now match only AWS's own events, and the queues refuse requests without TLS.
- **GitLab.** Changes are now keyed by project path. A hook GitLab redelivers from before the upgrade is stored once more.
- **Env values stored by 0.1.0.** 0.1.0 stored a changed env value in a Deployment, StatefulSet or DaemonSet in plain text. 0.3.0 no longer does, but changes already stored keep what they hold. Delete those changes or let retention expire them.

Anyone signed in keeps their session until it has been unused for an hour. A sign-in that was waiting for the identity provider during the upgrade must start again.
