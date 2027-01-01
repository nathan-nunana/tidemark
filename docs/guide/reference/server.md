# Server flags

`tidemark` takes each setting as a flag or an environment variable. The server chart sets them from its [values](charts.md), so you need these only to run the binary yourself. `tidemark --help` prints the same list. Flags that take a token or secret don't show their value in logs or `--help`.

## Listening and storage

| Flag | Environment variable | Default and meaning |
| --- | --- | --- |
| `--listen` | `TIDEMARK_LISTEN` | `127.0.0.1:7800`. Serves the UI and the read API. Loopback only, unless sign-in is set up or `--demo` runs alone. Without sign-in, reads are answered only for requests addressed to `localhost` |
| `--intake-listen` | `TIDEMARK_INTAKE_LISTEN` | None. A second address for what agents, webhooks and CI send: `/v1/events`, `/v1/actors`, `/v1/heartbeat`, `/v1/health-reports`, `/v1/webhooks/gitlab`, `/v1/webhooks/github`, `POST /v1/alerts`, `/v1/alerts/pagerduty`, `/v1/terraform/applies`, and `/healthz`. Nothing there reads changes, so it may face the network. GitLab, GitHub and PagerDuty webhooks need it |
| `--database-url` | `TIDEMARK_DATABASE_URL` | `sqlite://tidemark.db?mode=rwc`. Or a Postgres URL, such as `postgres://tidemark:<password>@db.example.com/tidemark?sslmode=verify-full` |
| `--retention-days` | `TIDEMARK_RETENTION_DAYS` | `90`. Days to keep changes, counted from when each happened. The read audit log expires with it too |
| `--alert-stale-hours` | `TIDEMARK_ALERT_STALE_HOURS` | None. Hours, 1 to 720, after which an open Alertmanager or Grafana alert that hasn't been sent again ends, at when it was last sent. Both send a firing alert again at every repeat interval, so set it well above that, such as 12 for Alertmanager's default of 4 hours |
| `--source-retention` | `TIDEMARK_SOURCE_RETENTION` | None. Days per source that override `--retention-days`, such as `kubernetes=30,cloudtrail=180`. Agent gaps follow the Kubernetes value |
| `--demo` | `TIDEMARK_DEMO` | Off. Loads the sample data into an in-memory database: a checkout outage, the two hours around it in two clusters, four alerts and some agent questions. Can't be combined with `--database-url`, `--intake-listen`, sign-in, the CloudTrail flags or any write token. Without `--services-file` or `--ranking-file` it may listen on any address, as in a container |

## Who may write

| Flag | Environment variable | Default and meaning |
| --- | --- | --- |
| `--senders-file` | `TIDEMARK_SENDERS_FILE` | None. The SHA-256 of each agent token, Terraform token and GitLab webhook secret, with what each may write for. See [the senders file](files.md#senders-file) |
| `--ingest-token` | `TIDEMARK_INGEST_TOKEN` | None. One token every agent may send, for any cluster. Prefer `--senders-file`. Without either, `POST /v1/events` answers 503 |
| `--terraform-token` | `TIDEMARK_TERRAFORM_TOKEN` | None. One token CI may send to `POST /v1/terraform/applies`, for any AWS account. Prefer one per CI job in `--senders-file`. Without either, applies answer 503 |
| `--gitlab-webhook-secret` | `TIDEMARK_GITLAB_WEBHOOK_SECRET` | None. One secret token every GitLab webhook may send, for any project. Prefer one per hook in `--senders-file`. Needs `--intake-listen`. Without either, GitLab webhooks answer 503 |
| `--github-webhook-secret` | `TIDEMARK_GITHUB_WEBHOOK_SECRET` | None. The secret GitHub signs each delivery with. Needs `--intake-listen`. Without it, GitHub webhooks answer 503 |
| `--alert-token` | `TIDEMARK_ALERT_TOKEN` | None. The bearer token Alertmanager and Grafana send to `POST /v1/alerts`. Without it, alerts answer 503 |
| `--pagerduty-webhook-secret` | `TIDEMARK_PAGERDUTY_WEBHOOK_SECRET` | None. The secret PagerDuty signs its webhooks with. Needs `--intake-listen`. Without it, PagerDuty webhooks answer 503 |

## AWS CloudTrail

| Flag | Environment variable | Default and meaning |
| --- | --- | --- |
| `--cloudtrail-queue-url` | `TIDEMARK_CLOUDTRAIL_QUEUE_URL` | None. The SQS queue EventBridge sends CloudTrail write calls to, as `deploy/terraform/cloudtrail` sets up. Credentials come from the default AWS chain and need only receive and delete. See [AWS CloudTrail](../sources/cloudtrail.md) |
| `--cloudtrail-backfill-regions` | `TIDEMARK_CLOUDTRAIL_BACKFILL_REGIONS` | None. Regions, comma separated, to load past write calls from at startup, from CloudTrail's event history. Needs `cloudtrail:LookupEvents` |
| `--cloudtrail-backfill-days` | `TIDEMARK_CLOUDTRAIL_BACKFILL_DAYS` | `90`. How far back the first backfill of a region reaches. CloudTrail keeps 90 days |

## Alert notes

| Flag | Environment variable | Default and meaning |
| --- | --- | --- |
| `--slack-webhook-url` | `TIDEMARK_SLACK_WEBHOOK_URL` | None. A Slack incoming webhook. Each firing alert's top 3 causes are posted there, and again 5 and 15 minutes after it started when they change. The channel sees every alert, whatever the teams |
| `--pagerduty-api-token` | `TIDEMARK_PAGERDUTY_API_TOKEN` | None. A PagerDuty REST API key. Incidents get a note with their top 3 causes, posted again as for Slack. Needs `--pagerduty-from` |
| `--pagerduty-from` | `TIDEMARK_PAGERDUTY_FROM` | None. The email of the PagerDuty user the notes are written as |
| `--pagerduty-api-url` | `TIDEMARK_PAGERDUTY_API_URL` | `https://api.pagerduty.com`. Use `https://api.eu.pagerduty.com` for an EU account |

## Sign-in

Set all of `--oidc-issuer`, `--oidc-client-id`, `--oidc-client-secret`, `--public-url` and `--teams-file` to turn on sign-in. Register `<public-url>auth/callback` as the redirect URI with your provider. Then `--listen` may be any address, and every page and read needs a sign-in. See [sign-in and teams](../install/eks.md#4-sign-in-and-teams).

| Flag | Environment variable | Default and meaning |
| --- | --- | --- |
| `--oidc-issuer` | `TIDEMARK_OIDC_ISSUER` | The provider's issuer URL, which serves `/.well-known/openid-configuration` |
| `--oidc-client-id` | `TIDEMARK_OIDC_CLIENT_ID` | The client ID |
| `--oidc-client-secret` | `TIDEMARK_OIDC_CLIENT_SECRET` | The client secret |
| `--oidc-scopes` | `TIDEMARK_OIDC_SCOPES` | `openid,email,profile`. Okta and Dex send groups only when you add `groups` |
| `--public-url` | `TIDEMARK_PUBLIC_URL` | Where users reach Tidemark, ending in `/`, such as `https://tidemark.example.com/`. HTTPS unless it's a loopback address |
| `--teams-file` | `TIDEMARK_TEAMS_FILE` | Which groups read what, and the agent tokens for `tm`. See [the teams file](files.md#teams-file) |

Sessions last 12 hours, or end after an hour unused. Groups come from the ID token's `groups` claim, or from userinfo when the token has none. Every signed-in read under `/v1` goes in the read audit log with the reader, path and status. People are named by their verified email, else their username, and each read also carries their OIDC subject.

## Ranking and the map

| Flag | Environment variable | Default and meaning |
| --- | --- | --- |
| `--services-file` | `TIDEMARK_SERVICES_FILE` | None, so the map has no links. See [the services file](files.md#services-file) |
| `--ranking-file` | `TIDEMARK_RANKING_FILE` | None, which means the defaults shown in [the ranking file](files.md#ranking-file) |

All four files are read at startup. Set `RUST_LOG` to change the log level, such as `RUST_LOG=debug`. Logs are JSON.
