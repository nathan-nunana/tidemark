# Ranking test suite

The v0.2 gate is that the real cause ranks in the top 3 in at least 4 of 5 past incidents. Each incident is a case file in [`crates/tidemark-server/ranking-cases/`](../crates/tidemark-server/ranking-cases/), and `cargo test` ranks every case with the default rules on each change. In CI, the scores appear in the summary of the `rust` job. To see them locally:

```bash
just ranking-cases
```

Only cases with `origin: incident` count towards the gate. Cases with `origin: sample` are made up to show a rule at work, and each must rank its cause in the top 3 on its own.

## Add a past incident

You need the alert, the changes in the hour before it, and which change caused it. Changes can come from Tidemark's Changes screen or `GET /v1/changes`, or be written from memory when Tidemark wasn't running then. Leave out anything you can't share: names can be changed, as long as they stay consistent across the file.

Copy [`checkout-outage.yaml`](../crates/tidemark-server/ranking-cases/checkout-outage.yaml) and fill in:

```yaml
name: Orders timeouts after an RDS parameter change   # unique, in a few words
origin: incident
alert:
  name: OrdersLatencyHigh        # the alert's name, which picks its window
  service: orders                # as the alert labelled it, if it did
  cluster: prod-eu-1             # the same for cluster, namespace and aws_account
  namespace: shop
  started_at: 2026-11-04T09:30:00Z
services:                        # the services file as it was, without its services: key
  orders:
    depends_on: [orders-db]
cause: orders-db-parameters      # the id of the change that caused it
changes:
  - id: orders-db-parameters     # any id unique in the file
    occurred_at: 2026-11-04T09:12:00Z
    received_at: 2026-11-04T09:19:00Z   # optional; CloudTrail is often minutes late
    source: cloudtrail           # kubernetes, cloudtrail, gitlab, github, terraform, argocd, flux or helm
    kind: config                 # deploy, config, scale, iam, network, secret or infra
    actor: arn:aws:sts::111122223333:assumed-role/dba/console   # leave out when unknown
    target: {name: orders-primary, aws_account: "111122223333"}
    service: orders-db           # leave out when no label or tag named it
    summary: ModifyDBInstance on orders-primary
    revisions: []                # commit SHAs, image digests or pipelines it shares with others
health:                          # optional; what the agents reported, by workload, oldest first
  - {workload: orders, status: healthy, at: 2026-11-04T09:00:00Z}
  - {workload: orders, status: failing, at: 2026-11-04T09:14:00Z}   # cluster and namespace default to the alert's
```

Include the changes that weren't the cause too: a case is only as good as its noise. Then run `just ranking-cases`. If the cause misses the top 3, keep the case anyway: it is what the gate measures, and the weights in [`deploy/ranking.example.yaml`](../deploy/ranking.example.yaml) are what to tune.
