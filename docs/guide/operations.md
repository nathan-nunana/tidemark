# Operations

Day-to-day care for a Tidemark install: backups, retention, rotating tokens and keys, what to watch, and serving it behind a proxy. The commands assume the charts are installed in the `tidemark` namespace as `tidemark` and `tidemark-agent`.

## Back up and restore

The server keeps everything in one database. Agents keep up to 10,000 unsent changes in memory and retry for as long as the server is unreachable, so stopping the server for a backup loses nothing. Changes made meanwhile arrive when it starts again.

### SQLite

The chart keeps SQLite on the `data-tidemark-0` volume. The database runs in WAL mode, so most recent writes live in `tidemark.db-wal` rather than `tidemark.db`. Copy all three files together, or the backup is missing data. Stop the server so they don't change mid-copy, and copy them out with a pod that mounts the volume:

```bash
kubectl -n tidemark scale statefulset/tidemark --replicas=0
kubectl -n tidemark wait --for=delete pod/tidemark-0 --timeout=2m
kubectl -n tidemark run tidemark-backup --restart=Never --image=busybox:1.37 --overrides='{
  "spec": {
    "securityContext": {"runAsUser": 65532, "runAsGroup": 65532},
    "volumes": [{"name": "data", "persistentVolumeClaim": {"claimName": "data-tidemark-0"}}],
    "containers": [{"name": "backup", "image": "busybox:1.37", "command": ["sleep", "3600"],
                    "volumeMounts": [{"name": "data", "mountPath": "/data"}]}]
  }
}'
kubectl -n tidemark wait --for=condition=Ready pod/tidemark-backup
kubectl -n tidemark exec tidemark-backup -- tar -C /data -cf - . > tidemark-backup.tar
kubectl -n tidemark delete pod tidemark-backup
kubectl -n tidemark scale statefulset/tidemark --replicas=1
```

Check it: `tar -xf tidemark-backup.tar && sqlite3 tidemark.db 'pragma integrity_check'` prints `ok`. A volume snapshot of `data-tidemark-0`, taken while the server is stopped, works too.

To restore, stop the server and start the same pod as above, then replace the files, delete the pod and scale the server back to 1:

```bash
kubectl -n tidemark exec tidemark-backup -- rm -f /data/tidemark.db /data/tidemark.db-wal /data/tidemark.db-shm
kubectl -n tidemark exec -i tidemark-backup -- tar -C /data -xf - < tidemark-backup.tar
```

Changes stored after the backup are gone, and agents don't send them again. Alerts and the read audit log go back to the backup too.

### Postgres

With `postgres.existingSecret` set, back up the database as you do any other, with `pg_dump` or your provider's snapshots. The server needs no stopping. Tidemark can't move data between SQLite and Postgres, so choose one at install.

## Retention

Once an hour the server deletes changes older than `retentionDays`, or the day count for their source in `sourceRetention`. With them go:

- alerts that ended before the cutoff, and the read audit log, at `retentionDays`;
- agent gaps and agents not heard from since, at the Kubernetes cutoff;
- health reports, except each workload's latest, so a workload that is still failing keeps showing as failing;
- agents' answers on the Ask an agent screen, at the shortest cutoff of any source, since an answer can quote any of them.

With `alerts.staleHours` set, the same hourly run ends Alertmanager and Grafana alerts that haven't been sent for that long. See [Alerts](alerts/alerts.md).

SQLite reuses the space deleted rows leave but doesn't give it back, so the file stays at its largest size. Size the volume for your busiest retention window.

## Rotate tokens and keys

The server reads its files and Secrets at startup. A `helm upgrade` that changes a file restarts it on its own; after changing a Secret, restart it with `kubectl -n tidemark rollout restart statefulset/tidemark`. Each senders and teams entry takes one hash, so a sender using the old token is refused with 403 from the moment the server restarts until it has the new one.

**An agent's ingest token.** Make a token, put its hash in that cluster's entry in `senders.yaml`, and upgrade the server. Then replace the token in the cluster's Secret and restart its agent:

```bash
token=$(openssl rand -hex 32)
printf %s "$token" | shasum -a 256 | cut -d' ' -f1   # the new token_sha256 for this cluster
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values --set-file senders=senders.yaml
kubectl -n tidemark create secret generic tidemark-ingest --from-literal=token="$token" \
  --dry-run=client -o yaml | kubectl apply -f -
unset token
kubectl -n tidemark rollout restart deployment/tidemark-agent
```

The agent is refused for the minute between the two steps. On restart it lists the cluster again, and changes made meanwhile arrive marked "Found late".

**Terraform tokens and GitLab secrets in `senders.yaml`.** Replace the hash, upgrade the server, then update the CI variable or the GitLab webhook. **Agent tokens in the teams file** work the same way: replace the hash, upgrade the server, then update the token where the agent runs.

**Single secrets:** the alert token, the GitHub and PagerDuty webhook secrets, the Slack webhook URL, the PagerDuty API key and the OIDC client secret. Update the Secret, restart the server, then update the sender. Alertmanager and PagerDuty retry what was refused meanwhile, and GitHub lets you redeliver it.

**The agent's HMAC key.** Replace the Secret and restart the agent. The hashes live only in the agent's memory, so nothing shows as changed.

**The audit webhook's token or certificate.** Replace the Secrets and restart the agent, then update the webhook config on each control-plane node and restart its API server. Audit events sent between the two are refused, so changes made then show `unknown` as the actor. The agent reads its certificate only at startup, so restart it after a renewal too.

## Watch Tidemark itself

Tidemark has no metrics endpoint yet. Watch these instead:

- **An agent offline.** `GET /v1/gaps` lists a gap with no `to` while an agent is silent, and the Sources screen marks it offline after 2 minutes. Alert on it, since changes in that cluster are being missed or found late.
- **The server.** The chart's probes use `/healthz`. The intake listener answers it too, so an external check can reach it through the same address agents use.
- **Logs.** Both log JSON. On the agent, `could not push to the server` means it is retrying, `the buffer is full because the server is unreachable` means it has started dropping changes, and `the server refused an item` means one was dropped as invalid. On the server, `could not expire old changes` means retention isn't running.
- **Disk.** For SQLite, the `data-tidemark-0` volume's usage.

## Behind a proxy

Until sign-in is set up, reads are answered only for requests addressed to `localhost`, so a proxy or ingress in front of the UI gets 403 with "reads are only served to localhost unless sign-in is set up". That is on purpose: without sign-in anyone who reaches the UI reads every change. Set up [sign-in](install/eks.md#4-sign-in-and-teams) to serve the UI through an ingress, or use `kubectl port-forward`.

The intake needs no sign-in and may sit behind a load balancer or ingress that terminates TLS, as [Install on EKS](install/eks.md) sets up. Agents outside the server's cluster refuse a plain `http://` intake URL.
