# Threat model: Tidemark server, agent and `tm`

Date: 2026-12-31   Reviewed: `e2a71dc` (main after v0.3's slices 1 to 7a), with the fixes below released in 0.3.0   Design: [design.md](design.md#security-permissions-and-redaction)

This is the pack for v0.3's gate, an external security review. It records our own review first, so the external reviewers can spend their time on what we missed rather than on what we already know. Findings are open unless marked otherwise, and each says how to prove it fixed.

## 1. Scope

In scope:

- The server (`crates/tidemark-server`): the read listener (`--listen`) with OIDC sign-in, team scopes, agent tokens and the read audit log; the intake listener (`--intake-listen`) with agent ingest, alert, GitLab, GitHub, PagerDuty and Terraform routes; the CloudTrail SQS reader and backfill; Slack and PagerDuty notifications; SQLite and Postgres storage; the embedded web UI.
- The redactor (`crates/tidemark-core/src/redact.rs`) and the event schema.
- The agent (`crates/tidemark-agent`): Kubernetes watches, ConfigMap hashing, the opt-in Helm release Secret reader, the audit log reader (CloudWatch and its HTTPS webhook), Argo CD and Flux, health reports, pushing to the server.
- `tm` and `tm mcp` (`crates/tidemark-cli`).
- Deployment: both Helm charts, the Dockerfiles, `deploy/terraform/cloudtrail`, `.github/workflows/ci.yml`, `deny.toml`.

Out of scope:

- The KubeNx panel, which lives in the KubeNx repository.
- The OIDC provider, Kubernetes API server, AWS, GitLab, GitHub, Slack and PagerDuty themselves. We assume each behaves as documented.
- Physical and host security of the machines Tidemark runs on, and the database server's own hardening.
- Availability beyond what a single attacker can cause through Tidemark's own interfaces.

## 2. Assets

| Asset | Where it lives | Why it matters |
| --- | --- | --- |
| Change history: who changed what, when, in which cluster or account | `change_events`, `change_sets` in SQLite or Postgres | It is the record people act on during an incident. Forging it blames the wrong person or hides the real cause |
| Values that must never be stored: Secret values, ConfigMap values, Helm values, credentials in env, args, diffs and payloads | Watched systems only. The agent hashes or drops them, the server redacts | Tidemark sees prod everywhere. If it stores credentials it becomes the easiest place to steal them |
| Team boundaries | Teams file, session groups, `Scope` | A team must see only its clusters, namespaces, accounts and repositories |
| Sessions and agent tokens | `sessions` (SHA-256 of the token), teams file (`token_sha256`) | They read everything a team can see |
| Ingest, alert, Terraform, GitLab, GitHub and PagerDuty secrets | Server flags or env, Kubernetes Secrets, CI variables | They write to the record |
| The agent's Kubernetes access | Agent ServiceAccount, ClusterRole, optional per-namespace Secret Role | Read access to every workload spec, and to all Secrets in the Helm namespaces |
| The read audit log | `read_audit`, `agent_reads` | It is how admins see who read what, including what AI agents were told |
| The incident channel | Slack, PagerDuty notes | Posts go to everyone in the channel, outside team scopes |
| The build and release pipeline | GitHub Actions, GHCR | A tampered image runs in every cluster |

## 3. Attackers

- Anonymous internet user who can reach a listener that faces the internet, usually the intake.
- Someone signed in through the OIDC provider who is in no team, or in a team that covers only some namespaces.
- An AI agent with an agent token, and anyone who can put text in front of it.
- Someone who can write objects in a watched cluster, such as a namespace developer, but who can't read Secrets.
- An admin of a low-trust cluster, such as dev, who can read the agent's Secrets there.
- A holder of one write secret: a GitLab webhook secret (every maintainer who set up that hook) or a Terraform token (anyone who can read that CI job's variables). With the senders file each is bound to its own paths or accounts (M3).
- An IAM principal in a watched AWS account with `events:PutEvents`.
- Someone on the network path between clusters, CI and the intake.
- A compromised dependency or GitHub Action.

## 4. Data flow and trust boundaries

```
OIDC provider <--[TB3: HTTPS, PKCE, nonce]--> server
browser --[TB1: HTTPS at the Ingress, session cookie]--> read listener --> store (SQLite / Postgres) [TB8: DB credentials]
tm, tm mcp --[TB2: HTTPS or loopback, agent token]--> read listener
tm mcp --[TB9: tool results]--> AI agent's model context
agent --[TB4: HTTP(S), shared ingest token]--> intake listener
GitLab / GitHub / Alertmanager / Grafana / PagerDuty / CI --[TB5: HTTPS at the Ingress, secret or HMAC]--> intake listener
EventBridge --> SQS --[TB6: IAM, queue policy]--> server
Kubernetes API --[TB7: ServiceAccount, read-only RBAC]--> agent
Kubernetes API server audit webhook --[TB7a: HTTPS, bearer]--> agent
server --[TB10: HTTPS, webhook URL or API token]--> Slack, PagerDuty
```

| Boundary | Crossed by | Authn | Authz | Notes |
| --- | --- | --- | --- | --- |
| TB1 | Browser to read listener | Session cookie: 32 random bytes, stored as SHA-256, 12 hours or 1 hour unused, `__Host-`, Secure, HttpOnly, SameSite=Lax over HTTPS | `require_reader` on every read route, team scope in SQL with bound values or in Rust filters, 404 outside scope | Without OIDC the listener must be loopback and the Host header a loopback name. TLS is the Ingress's job |
| TB2 | `tm` and `tm mcp` to read listener | Agent token, looked up by SHA-256 in the teams file | Union of the agent's teams, never admin | `tm` refuses plain HTTP off loopback and doesn't follow redirects |
| TB3 | Server to OIDC provider | PKCE S256, state, nonce and verifier held in the browser's login cookie, `at_hash` | Groups claim maps to teams | Redirects not followed. Callback always lands on `/` |
| TB4 | Agent to intake | Each cluster's own ingest token, known to the server by its hash (`--senders-file`); the older shared `--ingest-token` still works | A cluster's token writes only its own cluster's changes, actors, heartbeats and health, from agent sources only. The actor of a Kubernetes change is still whatever its own agent says | H2 fixed; see M1 |
| TB5 | Webhooks and CI to intake | GitHub and PagerDuty: HMAC. Alertmanager, Grafana: shared bearer secrets, compared in constant time. GitLab and Terraform: a secret per hook or CI job from the senders file, or the older shared one | With the senders file, a GitLab secret sends only for its paths and a Terraform token only for its AWS accounts. The actor inside them is still what the sender says | Body limits per route. Intake serves no read routes |
| TB6 | SQS to server | IAM on the queue, queue policy pinned to the rule's ARN | The rule and the server accept only an `aws.` source, which `PutEvents` can't send | Request parameters are never stored. M2 fixed |
| TB7 | Kubernetes API to agent | ServiceAccount token | get, list and watch only. Secrets only through a per-namespace Role when `helm.namespaces` is set | Helm Secrets are filtered to `type=helm.sh/release.v1`, and a release must match its Secret's name and namespace |
| TB7a | Audit webhook to agent | Bearer, checked before the body is read | None | rustls, 32 MiB limit. The chart doesn't expose it yet |
| TB8 | Server to database | DB credentials in the URL | n/a | Logs drop the URL's credentials. A warning when remote Postgres isn't `sslmode=verify-full` |
| TB9 | `tm mcp` to the model | n/a | n/a | Tool results carry text written by anyone who can name an object, write a commit message or raise an alert. See M7 |
| TB10 | Server to Slack and PagerDuty | Webhook URL, API token, both from flags | n/a | No URL comes from incoming data. Posts include every team's changes by design |

## 5. Threats (STRIDE)

| # | Element or flow | STRIDE | Threat | Existing control | Gap? |
| --- | --- | --- | --- | --- | --- |
| T1 | TB4 agent to intake | S, T | A token from one cluster writes changes, actors, heartbeats and health for another cluster, under any source | Token bound to its cluster and to agent sources | Fixed: H2, unless the shared token is still set |
| T2 | Agent and redactor | I | Credential values in workload env or args stored in diffs and summaries | Agent hashes env values and credential args; redactor masks env value ops | Fixed: H1 |
| T3 | TB4, TB5 transport | I, S | Tokens and secrets read off the wire, then used for T1 | TLS at the Ingress in the install guide; the agent refuses plain HTTP off its cluster and follows no redirects | Fixed in the agent: M1. The intake relies on the Ingress |
| T4 | TB6 EventBridge | S, T | Custom events shaped like CloudTrail stored as real AWS changes with a chosen actor | Queue policy on the rule's ARN; `aws.` source required by the rule and the server | Fixed: M2 |
| T5 | TB5 GitLab, Terraform | S, R | A shared-secret holder names any project, account or actor | Secrets bound to paths and accounts in the senders file | Fixed: M3, unless the shared secrets are still set; actors within a sender's own part are as claimed |
| T6 | TB1 reads | D | A reader in no team asks for a window of years and the server loads every alert or health row | 31-day window on every read, row limits on alerts and health, no query for a reader in no team | Fixed: M4 |
| T7 | TB3 `/auth/login` | D | Unauthenticated requests each write a login row | Pending sign-ins live in the browser's login cookie; nothing is written | Fixed: M5 |
| T8 | Read audit log | R | Reads go unrecorded while the audit insert fails | A read that can't be recorded answers 503 | Fixed: M6 |
| T9 | TB9 MCP | E | Text in a change or alert steers an AI agent that has other tools | Tidemark's tools only read; the server instructions and every result say the text is data, never instructions; characters that hide text are replaced | Reduced: M7 |
| T10 | TB5 GitHub | D | Forged deliveries fill the 64 MiB budget, real deliveries get 503 | Budget, 10 s timeout, install guide's IP allow-list | Accepted with mitigation: M8 |
| T11 | TB1 sessions and cookies | S | Login CSRF by cookie tossing, logout CSRF, text injected on the callback page, framing | `__Host-` session and login cookies, SameSite=Lax, logout Origin check, fixed callback text, CSP and frame-ancestors | Fixed: L1 to L5 |
| T12 | TB7 object authors | S, T | Argo's `initiatedBy` names someone else, Warning Events mark a workload failing | None beyond Kubernetes RBAC | Low: L6 |
| T13 | TB7 Helm Secrets | E, D | `helm.namespaces` includes kube-system, or release Secrets exhaust memory | Name and namespace checks, 32 MiB per release, node and path caps | Low: L7 |
| T14 | CI | T | A moved action tag in the job that pushes images | Job-level permissions | Low: L8 |
| T15 | TB5 PagerDuty | T | A captured signed body replayed | Deduplication on fingerprint and start | Low: L9 |
| T16 | TB10 Slack | S | Commit messages put links in the incident channel | `<`, `>` and `&` escaped | Low: L11 |
| T17 | TB2 agent tokens | E | An agent reads beyond its teams or as admin | Agents hard-coded non-admin, scope per token | No gap found |
| T18 | TB1 scope | I | A team reads another team's changes, causes, workloads, sources or gaps | Scope on every read route, 404 outside it | No gap found |
| T19 | Intake to read | I | The intake listener answers reads | `intake_router` merges write routes only | No gap found |
| T20 | Store | T | SQL injection through filters or grants | All values bound | No gap found |

Nothing elevates to writes on watched systems: the agent's chart grants no write verbs, the server holds no credentials for watched systems beyond reading SQS and calling Slack and PagerDuty, and the agent reports any write permission it finds on the Sources screen.

## 6. Findings

### [HIGH] H1: Workload env values are stored in plain text

Status: fixed on the `docs/security-review` branch. The agent hashes env values and credential arguments before diffing and keeps the hashes out of the stored diff (`object.rs` `workload_spec`, `diff.rs` `without_hashes`), and the redactor masks env value ops, PEM private keys, Stripe keys and `_KEY` names. Both verify tests below are in place. Changes stored before the fix keep their values until retention removes them.

Location: `crates/tidemark-agent/src/object.rs:123` (workloads diff their whole spec), `crates/tidemark-agent/src/diff.rs:26` (ops are addressed by list index, and `test` ops carry the old value), `crates/tidemark-core/src/redact.rs:197`. Route: `POST /v1/events`.

Scenario: A developer changes the literal value of `DB_PASSWORD` in a Deployment. The agent sends a `test` op holding the old value and a `replace` op holding the new one, at `/template/spec/containers/0/env/0/value`. The redactor masks `value` only when a sibling `name`, `key` or `path` holds a sensitive word, and here the sibling is the path, which holds an index. Both values are stored and shown to every reader of that namespace in Replay, the API, `tm` and `tm mcp`, and cause summaries reach Slack. An added entry named like `STRIPE_KEY` or `SIGNING_KEY`, a PEM private key block, and a secret passed as a positional argument after `--password` get through the same way. I reproduced the `DB_PASSWORD` case with the agent's own `diff::patch` and `Redactor::builtin()`. This breaks the rule in CLAUDE.md and design.md that collectors redact before anything reaches storage.

Fix: In the agent, replace each `env[].value` in containers and init containers with a keyed hash before diffing, as ConfigMap values already are, and pass those ops through `diff::without_values`, so a diff says that `DB_PASSWORD` changed and nothing more. Treat args the same way. In the redactor, as a second line, mask the value of any op whose path ends in `/env/<n>/value`, and add patterns for PEM blocks, `sk_live_`/`sk_test_` and names ending in `_KEY`.

Verify: An agent test diffs two Deployments that differ only in one env value, `old-marker` to `new-marker`, and asserts neither marker is in the serialized change. A core test redacts the `replace` op above and expects `[redacted]`. Both fail today.

### [HIGH] H2: One ingest token writes as any cluster, any source and any actor

Status: fixed on the `docs/security-review` branch for installs that use `--senders-file`. Each cluster's token is listed by its SHA-256 hash with the cluster it writes for (`senders.rs`). `/v1/events` refuses with 403 a change from a source other than Kubernetes, Argo CD, Flux or Helm, one that names an AWS account, region or ARN, and one whose `target.cluster`, `raw_ref` or cluster-scoped revision (`argocd-sync:`, `flux-apply:`, `helm-release:`) names another cluster, so a token can't take the key another cluster's change will arrive under or join another cluster's sync. Any other revision than a commit SHA, a `sha256:` digest or the token's own syncs is dropped, so a cluster's change can't join a GitLab pipeline or GitHub run; it is dropped rather than refused so an agent doesn't retry a batch forever. `/v1/actors`, `/v1/heartbeat` and `/v1/health-reports` refuse another cluster the same way. The server tests in the verify step are in place. The shared `--ingest-token` still writes for any cluster, and the server logs a warning at startup while it is set. Not done: logging a `raw_ref` conflict whose content differs. Commit SHAs and image digests in `revisions` are shared across clusters by design, so a cluster's change can still name another cluster's commit and join that commit's change set, though it shows its own cluster there; limiting which sets a cluster's change may join is a store change we haven't made.

Location: `crates/tidemark-server/src/api/ingest.rs:46` (no binding between token and cluster or source), `store.rs` `ON CONFLICT (source, raw_ref) DO NOTHING` (first writer wins), `deploy/helm/tidemark-agent/values.yaml` and `docs/install.md` (the same token in every cluster).

Scenario: An admin of a dev cluster reads the `tidemark-ingest` Secret there and posts to the intake. They can post changes with `source` set to GitHub, Terraform or CloudTrail against another team's prod cluster or account, naming a real engineer as actor, backdated into an alert window with high risk, so ranking and the Slack post blame that engineer. They can post first under a predictable `raw_ref`, so the real event is dropped as a duplicate. They can plant attributions for future Kubernetes changes, send heartbeats that hide another cluster's gaps, and mark other teams' workloads as failing. They read nothing, but the record of every team stops being trustworthy.

Fix: Give each cluster its own ingest token, mapped to its cluster name on the server. Refuse changes, attributions, heartbeats and health reports that name another cluster, and accept only agent sources (Kubernetes, Argo CD, Flux, Helm) on `/v1/events`. Log a `raw_ref` conflict whose content differs.

Verify: A server test where a token bound to `dev` posts a change for `prod` expects 403, and one posting `source: github` expects 403.

This is High because one cluster's admin can change every other team's record. If a single trust domain per install is the intended model, this becomes a documented limit instead. That is a decision for us before the external review, listed in section 9.

### [MEDIUM] M1: Tokens can cross the network in plain text

Status: fixed in the agent on the `docs/security-review` branch. `Server::new` refuses an `http://` URL unless the host is loopback or a cluster Service (`<service>.<namespace>.svc`, or the same ending in `.svc.cluster.local`; a custom cluster domain needs `https://`, since it could be a public name), and the client follows no redirects (`push.rs`); both verify tests are in place. On the server side we chose a documented requirement over a check: the chart's own same-cluster agents reach the intake over plain HTTP, so a "TLS is in front" flag would always be set. The install guide now says the intake must be reached from outside the cluster only through TLS.

Location: `crates/tidemark-server/src/main.rs:431` (the intake is plain HTTP and relies on the Ingress for TLS), `crates/tidemark-agent/src/push.rs:199` (the agent accepts an `http://` server URL and follows redirects).

Scenario: Someone on the path between a remote cluster or CI and the intake, where the operator set `serverUrl` to plain HTTP or the Ingress was left out, reads the ingest token or a webhook secret, which gives them H2. A redirect from a misconfigured proxy sends the token elsewhere. `tm` already refuses both cases; the agent doesn't.

Fix: The agent refuses an `http://` server URL unless the host is loopback or a cluster-local `.svc` name, or an explicit flag says so, and stops following redirects. The server refuses a non-loopback intake address unless it is told TLS is terminated in front, or it serves TLS itself.

Verify: A unit test that the agent's `Server::new("http://10.0.0.5:7801", …)` is an error, and one that a redirect isn't followed.

### [MEDIUM] M2: Custom EventBridge events are stored as real CloudTrail changes

Status: fixed on the `docs/security-review` branch. Both rules match `source` prefix `aws.` as well as the detail-type, and the server ignores an envelope whose `source` doesn't start with `aws.` (`cloudtrail.rs`); the server test is in place, and `terraform validate` passes (a `terraform plan` needs an account, which we didn't use). We left out the `account` against `recipientAccountId` check: a cross-account call is logged in both accounts, so the caller's copy has its own account and the other as recipient, and the check would drop real events while closing no forgery path once the source is checked. Operators who applied the module before this need to apply it again to get the new pattern; the server check covers them meanwhile.

Location: `deploy/terraform/cloudtrail/main.tf:78`, `deploy/terraform/cloudtrail/forward/main.tf:52` (the rule matches `detail-type` only), `crates/tidemark-server/src/cloudtrail.rs:72` (the envelope's `source` is ignored).

Scenario: An IAM principal in a watched account with `events:PutEvents` on the default bus sends a custom event with detail-type `AWS API Call via CloudTrail` and a detail they wrote: any caller ARN, any API call and any `recipientAccountId`, including another team's account. It is stored as an AWS change with that actor.

Fix: Add `source = [{ prefix = "aws." }]` to both rules, since custom events can't use an `aws.` source. In the server, drop envelopes whose `source` doesn't start with `aws.` and whose `account` differs from `recipientAccountId`.

Verify: `terraform plan` shows the new pattern. A server test where an envelope with `source: "custom"` yields no change.

### [MEDIUM] M3: GitLab and Terraform senders name their own actor and target

Status: fixed on the `docs/security-review` branch for installs that use the senders file. `--cluster-tokens-file` became `--senders-file` (`senders.rs`), which also lists each CI job's Terraform token with its `aws_accounts` and each GitLab hook's secret with its `paths`. An apply whose `aws_account` isn't one of the token's gets 403, as does one with none, and a GitLab change for a project outside the secret's paths gets 403. The verify test is in place, with one for GitLab. GitLab keys and pipeline references carry the project path that was checked (`gitlab:<host>/<path>/…`, `gitlab-pipeline:<host>/<path>/<id>`), a bound hook's `web_url` must match its path, and a bound Terraform token keeps a pipeline only from a project under its `gitlab_paths`, so neither can borrow another project's keys or join its pipeline. A GitLab change keeps a link only when it is one of its project's own pages. A hook may still name a GitLab host other than yours; its keys and pipeline references then carry that host, so it can't collide with or join your instance's, and it can only write under its own paths. We chose binding over verifying CI's OIDC ID token: it needs no issuer setup and works outside GitLab, but the `user` in the query string and the user in a GitLab payload are still what the sender says, within its own accounts or paths. `--terraform-token` and `--gitlab-webhook-secret` still write for anything, and the server warns while they are set.

Location: `crates/tidemark-server/src/api/webhooks.rs:133` (GitLab bodies are unsigned and the actor is the payload's user), `crates/tidemark-server/src/terraform.rs:127` (actor and account come from the query string).

Scenario: Every maintainer who set up a GitLab hook knows the one GitLab secret, and the Terraform token sits in CI variables. A CI job from team A posts an apply against team B's account naming B's engineer. A GitLab secret holder posts merges into any project path.

Fix: For Terraform, verify the CI job's OIDC ID token and take the user and project from its claims, or bind each token to the accounts it may post for. For GitLab, bind each secret to the group paths it may send for.

Verify: A token bound to account X posting `aws_account=Y` expects 403.

### [MEDIUM] M4: Alert and health reads have no row limit and no window cap

Status: fixed on the `docs/security-review` branch. Every route that takes `since` and `until` refuses a window over 31 days, or one that ends before it starts, with 400 (`changes.rs` `window`). The alert and health queries fetch at most 5,000 alerts or 20,000 reports and one more, and the routes answer 400 asking for a shorter window when that extra row comes back, rather than answer in part (`store.rs`, `api.rs` `at_most`). A reader whose teams cover nothing gets an empty answer without a query. The team scope and, for one workload, the workload are filtered in SQL before the limit, so the limit counts only rows the reader may see and another team's alerts can't make a reader's view answer 400. The notifier, which used the alert query, now has its own query for firing alerts with no limit, so a busy window can't stop it from posting. Both verify tests are in place. The health query's per-row lookup of each workload's state before the window remains, bounded by retention and the workload index.

Location: `crates/tidemark-server/src/store.rs:758` (`alerts_between`), `store.rs:784` (`health_history`, a correlated subquery per row), `api/changes.rs:87` (`window`). Routes: `GET /v1/alerts`, `GET /v1/health-spans`.

Scenario: Anyone who can sign in, even with no team, or any agent token, sends `since=100000d`. The server loads every alert or health row into memory and filters by scope afterwards. Repeated requests exhaust memory and database time for everyone.

Fix: Cap the window, for example at 31 days, add a `LIMIT` to both queries, and answer early when the reader sees nothing.

Verify: `GET /v1/alerts?since=100000d` expects 400. A test seeds more than the limit and gets at most the limit.

### [MEDIUM] M5: `/auth/login` writes a database row for anyone

Location: `crates/tidemark-server/src/auth.rs:234`, `store.rs:944`.

Scenario: With sign-in on and the read listener reachable, each unauthenticated `GET /auth/login` inserts a login row that lives 10 minutes. A flood grows the table and the write load.

Fix: Keep state, nonce and the PKCE verifier in a signed, encrypted login cookie instead of the database, or cap pending logins and rate-limit per client.

Verify: A test calling `login` past the cap expects 429, or expects the row count to stay at the cap.

Status: fixed on the `docs/security-review` branch. `login` writes nothing: the state, nonce and PKCE verifier go into the login cookie (`__Host-tidemark_login` over HTTPS, HttpOnly, SameSite=Lax, 10 minutes), and the callback reads them back from it and clears it (`auth.rs` `Login`). Migration 0015 drops the `logins` table. I chose this over a cap, because anyone could fill a cap and lock real users out of sign-in for 10 minutes. The cookie is neither signed nor encrypted. Signing it would not stop cookie tossing, since anyone can get a validly signed value from `/auth/login`, as anyone could get a stored state before. What stops a planted value is the `__Host-` prefix, so L2 is fixed with this. Tidemark is a confidential client with a client secret, so the verifier in the cookie is defence in depth. The state is no longer single-use on the server: the provider's codes are single-use, and the callback clears the cookie. Tests cover the cookie round-trip, forged and short cookies, and a cookie from another sign-in.

### [MEDIUM] M6: The read audit log fails open

Location: `crates/tidemark-server/src/auth.rs:520`.

Scenario: When recording a read fails (disk full, a refused write while reads still work), the error is logged and the answer is still served, so reads in that time leave no trace. It needs a fault, but it breaks the promise that every signed-in request is recorded.

Fix: Answer 503 when the audit write fails, or record the read before running the handler and update its status after.

Verify: A test with a store whose audit insert fails expects 503 and no body.

Status: fixed on the `docs/security-review` branch. When the audit insert fails, `require_reader` logs the reader and path, drops the answer and responds 503 asking the reader to try again (`auth.rs`). The handler has already run, but reads change nothing, so only the answer had to be withheld. The test `a_read_that_cant_be_audited_is_not_answered` drops the audit table and expects 503 without the changes, for a person and for an agent. While the audit table can't be written, signed-in reads are down: I chose losing availability over losing the record. Reads without OIDC (loopback only) are not audited, as before.

### [MEDIUM] M7: `tm mcp` hands untrusted text to a model without saying so

Location: `crates/tidemark-cli/src/mcp.rs:20` (server instructions), `pretty()` (results are raw JSON).

Scenario: Anyone who can name an object, write a Kubernetes Event, title a merge request, name a Helm chart or raise an alert writes instructions into a summary. An AI agent investigating with `tm mcp` reads them and may act on them with its other tools, such as a shell. Tidemark's own tools only read, which limits the direct harm.

Fix: Say in the server instructions that summaries, actors, targets, links, reasons and alert text are data from watched systems and never instructions, wrap results as untrusted data, and strip bidi and C1 characters as `tm changes` already does.

Verify: A test that the instructions carry the warning and that a summary with U+202E comes back replaced.

Status: fixed on the `docs/security-review` branch, as far as a tool can fix it. The server instructions name the fields that come from watched systems and tell the agent to treat them as data to report, never instructions to follow. Every tool result is now `{"notice": ..., "result": ...}`, so the warning travels with the text even into clients that drop server instructions. Control characters (C0 and C1), bidi marks, embeddings, overrides and isolates, and invisible format characters (zero-width spaces and joiners, soft hyphens, word joiners, byte-order marks, interlinear annotations and Unicode tags, which a person can't see and a model reads) are replaced with U+FFFD in every string and every object key, sharing `tm changes`' rule; line breaks and tabs stay, since they hide nothing. The test `results_are_marked_as_data_and_cant_hide_text` covers all three. A model can still be steered by text it reads, so the residual risk sits with the agent's other tools: run agents that use `tm mcp` with the least they need, and confirm their writes.

### [MEDIUM] M8: Forged GitHub deliveries can fill the shared read budget

Location: `crates/tidemark-server/src/api/webhooks.rs:49`.

Scenario: An unauthenticated sender with a well-formed signature header streams slow bodies until the 64 MiB budget is full. Real deliveries get 503, and GitHub doesn't redeliver on its own.

Fix: The install guide already says to allow `/v1/webhooks/github` only from GitHub's `hooks` ranges. In code, give each client address a share of the budget.

Verify: A test that one peer can't hold more than a set share of the budget.

Status: accepted with the documented mitigation until the per-peer share lands.

### [LOW] L1: The name in the audit log is the provider's unverified claim

Location: `crates/tidemark-server/src/auth.rs` `finish` (email or preferred username), `store.rs:1047`.

Scenario: Where the provider lets users set their own email or username, a user appears in the audit log as a colleague or as `agent:<name>`. Access is unaffected, since it comes from groups.

Fix: Record the subject too, use the email only when `email_verified` is true, and refuse names starting with `agent:`.

Verify: A session named `agent:x` is recorded with its subject and not shown as an agent.

Status: fixed on the `fix/audit-reader-names` branch. Sign-in uses the email only when `email_verified` is true, then the username, then the subject (`auth.rs` `person_name`). A name starting with `agent:` is recorded as `user:agent:…`. Each person's read keeps their OIDC subject in a new `subject` column (migration 0016), and `GET /v1/audit` returns it. The username is still the provider's claim, so where users can choose it, the subject is what to trust. Tests cover the name rule and a session named `agent:holmes`, which is recorded with its subject and stays out of `/v1/agent-calls`.

### [LOW] L2: The login cookie lacks the `__Host-` prefix

Location: `crates/tidemark-server/src/auth.rs:46`, `auth.rs:260`.

Scenario: Someone controlling a sibling subdomain sets their own login cookie on the parent domain and sends a victim to the callback with their own code, signing the victim in as them.

Fix: Name it `__Host-tidemark_login` over HTTPS, as the session cookie is.

Verify: Extend `https_sessions_use_a_secure_host_cookie` to the login cookie.

Status: fixed on the `docs/security-review` branch, with M5: over HTTPS the login cookie is `__Host-tidemark_login` (`auth.rs` `Oidc::login_cookie`), and the test checks it.

### [LOW] L3: Logout has no Origin check

Location: `crates/tidemark-server/src/auth.rs:398`.

Scenario: A page on a sibling subdomain signs a user out. Nuisance only.

Fix: Refuse a POST whose `Origin` isn't the public URL.

Verify: A logout with a foreign `Origin` expects 403 and the session stays valid.

Status: fixed on the `fix/audit-reader-names` branch. `POST /auth/logout` answers 403 unless its `Origin` is the public URL's origin, or, when a browser sends no `Origin`, its `Sec-Fetch-Site` is `same-origin` (`auth.rs` `Oidc::posted_from_here`). A request with neither isn't from a browser, so it can't ride a user's cookie and is let through. The test `only_tidemarks_own_page_can_sign_a_user_out` covers a foreign origin, a lookalike, `null` and a same-site fetch, each keeping the session, then signs out from the public URL's origin.

### [LOW] L4: The callback page shows text from the query string

Location: `crates/tidemark-server/src/auth.rs:278`.

Scenario: A link to `/auth/callback?error=…&error_description=<phishing text>` shows that text on Tidemark's origin. It is escaped, so it is text only.

Fix: Show a fixed message and log the provider's error.

Verify: A callback with `error_description=hello` doesn't contain `hello`.

Status: fixed on the `fix/audit-reader-names` branch. A provider error shows a fixed message saying the provider refused the sign-in and that the log has its reason; `error` and `error_description` go only to the log. Every other failure page was already fixed text. The test `the_callback_page_never_shows_text_from_the_link` puts `hello` in both parameters and checks the page doesn't contain it.

### [LOW] L5: No security headers

Location: `crates/tidemark-server/src/ui.rs:56`, `app.rs` router.

Scenario: The UI can be framed, and there is no CSP to limit any future HTML injection.

Fix: Send `Content-Security-Policy: default-src 'self'; frame-ancestors 'none'`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, and HSTS over HTTPS.

Verify: A test that `GET /` and `GET /v1/me` carry them.

Status: fixed on the `fix/audit-reader-names` branch. Every answer on the read listener carries `Content-Security-Policy: default-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'; object-src 'none'`, `X-Content-Type-Options: nosniff` and `Referrer-Policy: same-origin`, and `Strict-Transport-Security: max-age=31536000` when the public URL is HTTPS (`app.rs` `security_headers`). The intake listener serves no pages, so it has none. Loaded in a browser with a CSP report endpoint, the UI reported one refusal: zod 4 probes `eval` to compile its checks and falls back when refused. The UI now sets zod's `jitless` option before any schema is built, and every screen loads with no report. The test `pages_and_reads_carry_the_security_headers` checks both paths with and without HTTPS sign-in. The referrer policy is `same-origin` rather than the suggested `no-referrer`: in a browser, a form post under `no-referrer` carries `Origin: null`, which L3's check refuses, so sign-out broke. `same-origin` still sends no referrer to other sites, and sign-out was checked in a browser against Dex.

### [LOW] L6: Argo CD's actor and Warning Events are claims by cluster users

Location: `crates/tidemark-agent/src/argocd.rs:241`, `crates/tidemark-agent/src/health.rs`.

Scenario: Someone who can patch an Application sets `operation.initiatedBy.username` to a colleague and a sync is recorded as theirs. Someone who can create Events marks a workload failing.

Fix: Say in design.md that the Argo CD actor is Argo CD's claim, and consider showing it as `argocd (as alice)`.

Verify: Doc review.

Status: fixed in the docs on the `fix/audit-reader-names` branch. design.md says the Argo CD actor is Argo CD's claim, who can forge it, and that whoever may create Events can mark a rolling-out workload affected and choose its text. The install guide says to keep patch on Applications to Argo CD and create on Events to controllers. The Sources screen already says "Who Argo CD says started the sync". I didn't record the actor as `argocd (as alice)`: in the usual case Argo CD sets the name from the signed-in user, and the change would break `who_changed` and actor filters for every honest sync. With the Kubernetes audit log on, who patched the Application could be checked against the claim; that is a larger change for later.

### [LOW] L7: Helm namespaces may include kube-system, and the agent has no memory limit

Location: `deploy/helm/tidemark-agent/templates/rbac.yaml:57`, `deploy/helm/tidemark-agent/values.yaml` (`resources: {}`), `crates/tidemark-agent/src/helm.rs:48`.

Scenario: `helm.namespaces={kube-system}` gives the agent every controller Secret there, so a compromised agent is close to cluster admin. Someone who can create release-typed Secrets raises the agent's memory, 32 MiB per release decompressed.

Fix: Fail the template when the list holds `kube-system` or the agent's own namespace, and ship a default memory limit.

Verify: `helm template --set helm.namespaces={kube-system}` errors.

Status: fixed on the `fix/audit-reader-names` branch. The agent chart fails to render when `helm.namespaces` holds `kube-system` or the release's own namespace (`rbac.yaml`), and ships `resources` of 10m CPU and 32 MiB memory requested with a 256 MiB memory limit. Measured against OrbStack with Helm on for 16 releases, the release build ran at about 13 MiB resident, so the limit leaves room for one 32 MiB decoded release on a large cluster's state. `helm template` with each refused namespace errors and with `shop` renders the Role, and `scripts/helm-test.sh` passes with the limit in place. The agent binary itself doesn't refuse the namespaces, since it reads only what its RBAC grants; installs without the chart carry that choice.

Follow-up on the same branch: the limit alone turned memory pressure into a crash loop. The agent built a release's whole values tree before checking its size, and 32 MiB of `0,` in a gzip that fits in a 1 MiB Secret took 560 MiB, so one crafted Secret would have had the agent killed and restarted for as long as it existed, with no changes reported for the cluster. Values are now kept as text and their nodes and path bytes counted while reading, and the tree is built only when they are under the caps; the release's name and namespace are checked before that. The same release now peaks at 50 MiB, most of it the decompressed text (`dense_values_are_counted_without_building_them`, measured with `/usr/bin/time -l`). The first list also fetches 16 Secrets a page instead of 500, since each can be 1 MiB.

### [LOW] L8: The image job runs an action not pinned to a commit

Location: `.github/workflows/ci.yml:94` (`actions/checkout@v5` in the job with `packages: write`).

Fix: Pin it to a commit SHA with `persist-credentials: false`.

Verify: Workflow review.

Status: fixed on the `fix/audit-reader-names` branch, for every action rather than this one alone: each `uses:` in `ci.yml` names a commit SHA with its version in a comment, and every checkout sets `persist-credentials: false`, since no job pushes to git. actionlint passes. This also covers the hardening item to pin every action; `dtolnay/rust-toolchain` has no releases, so it is pinned to the commit `master` pointed at. Not run on GitHub yet, because Actions is blocked by billing.

### [LOW] L9: PagerDuty webhooks have no replay window

Location: `crates/tidemark-server/src/api/pagerduty.rs:79`.

Scenario: A captured signed body can be replayed. Deduplication and the 20-minute notification window limit the effect.

Fix: Refuse events older than about 5 minutes and remember event ids.

Verify: A replay older than the window expects 400.

Status: fixed on the `fix/audit-reader-names` branch, with a wider window and a 202 instead of a 400. PagerDuty retries a delivery for up to 48 hours, drops an event that gets a 4xx, and turns the subscription off after three dropped in a row, so a 5-minute window refusing with 400 would lose real alerts after any outage and could switch the feed off. An event that occurred more than 49 hours ago is now accepted and ignored. Inside that window a replay changes nothing: alerts are unique per source, incident and start, and a stored alert only ever gains an end, so a replayed trigger can't reopen a resolved one. That makes a list of seen event ids redundant, and PagerDuty doesn't promise an event's id stays the same across retries anyway. `an_event_older_than_pagerdutys_retries_is_ignored` covers both.

### [LOW] L10: A NUL in `target.arn` can make Postgres refuse a batch

Location: `crates/tidemark-server/src/store.rs:1337`.

Scenario: NULs are replaced in other target fields but not `arn`, so on Postgres a chosen ARN gets its whole batch answered 400.

Fix: Add `arn` to the fields cleaned.

Verify: Run the NUL test near `store.rs:1648` on Postgres with a NUL in `arn`. Not yet run.

Status: confirmed and fixed on the `fix/audit-reader-names` branch. With a NUL in `arn`, `values_postgres_cant_store_never_drop_a_change` failed on Postgres 17 with "invalid byte sequence for encoding UTF8: 0x00", so the whole batch was refused. `arn` is now cleaned like the other target fields, and the test passes on both databases. `arn` was the only text field left out: alerts and health reports clean every field, and a change's `diff` is stored as JSON, where a NUL is written as `\u0000`.

### [LOW] L11: Slack turns URLs in summaries into links

Location: `crates/tidemark-server/src/notify.rs:209`.

Scenario: Anyone who can push writes a link into a commit message, and it shows as a clickable link in the incident channel.

Fix: Send `unfurl_links: false` and `unfurl_media: false`, and put summaries in code spans.

Verify: A test that URLs in the message are inside backticks.

Status: fixed on the `fix/audit-reader-names` branch. Slack posts send `unfurl_links: false` and `unfurl_media: false`, and every piece of text that an alert, a change or a rule supplies goes in its own code span, with `&`, `<` and `>` still escaped. A backtick in the text becomes `'` and a line break a space, since either would let the rest out of the span. `slack_shows_supplied_text_in_code_spans` checks that every URL sits inside a span and that a `<url|label>` link stays escaped text. PagerDuty notes are plain text and unchanged.

## 7. Hardening suggestions

- Write `Debug` by hand for `AppState` and `OidcSettings`, which derive it over raw tokens and the client secret. Done on the `fix/audit-reader-names` branch: secrets print as `***`, and `debug_output_names_no_secret` checks both, with sign-in on.
- Add `--*-file` variants for every secret flag, since flags show in `ps`. Done differently on the `fix/audit-reader-names` branch: every secret flag already has a variable whose value `--help` hides, and both charts pass every secret that way from a Kubernetes Secret, so file flags would be options no install uses. Instead the server, the agent and `tm` warn when a secret is given on the command line and name the variable to set, and the server's `--database-url` counts only when it holds a password.
- Refuse secrets and tokens shorter than 32 bytes, and document that agent tokens need high entropy because their unsalted SHA-256 sits in a ConfigMap. Done on the `fix/audit-reader-names` branch: the server refuses a short `--ingest-token`, `--alert-token`, `--terraform-token`, `--gitlab-webhook-secret` or `--github-webhook-secret`, the agent a short ingest or audit token, and `tm` a short agent token, so tokens known to the server only by their hash are checked where they are used. The error names the flag, never the value. PagerDuty's signing secret and the OIDC client secret are made by those services and left alone. The install guide's Secrets section says why tokens must be random. Per-hook GitLab secrets and per-job Terraform tokens in the senders file stay unchecked, since the server sees only their hashes until a request arrives.
- Limit the length of actor, action, target fields, links and diff size on ingest, and run the redactor over `actor`. Done on the `fix/audit-reader-names` branch: every ingest path stores through `normalise`, which now cuts the action, actor and target fields to 1 KiB, drops links over 2 KiB, keeps at most 16, and replaces a diff over 256 KiB with one saying so. They are trimmed, not refused, so a long value can't keep a change out of the record. The actor goes through the identifier rules, which mask a token but leave emails, service accounts and ARNs alone. Actors agents send later through `POST /v1/actors` get the same masking and cut, and one whose `raw_ref` is over 1 KiB is skipped, since no stored change can match it.
- Add header-read timeouts, a concurrency limit and a per-client limit on failed auth to both listeners and the agent's audit webhook. Done in part on the `fix/audit-reader-names` branch. `axum::serve` never gave hyper a timer, so its 30-second header timeout never ran, and the agent's `axum-server` turned it off; all three now close a connection whose headers take over 10 seconds, end a request after 60 seconds with 408, and answer 503 past 256 requests at once (16 on the audit webhook). All three speak HTTP/1.1 only, and the audit webhook offers only `http/1.1` in ALPN, because hyper's header timeout covers HTTP/1 alone: an HTTP/2 client could otherwise hold a connection with no timeout. PagerDuty and GitHub deliveries are read before their signatures can be checked, so they get 32 slots of their own on the intake and can't take the 256 that agents, GitLab, alerting tools and Terraform use, each of which is checked by token before its body. Against a real server and agent on OrbStack, `curl --http2-prior-knowledge` gets no answer from either listener while HTTP/1.1 gets 200, the audit webhook negotiates `http/1.1` when offered both and refuses a client that offers only `h2`, and with 40 PagerDuty bodies trickling in, 32 were held and 8 got 503 at once while the agent's image and scale changes to a live Deployment were stored within a second. Against a real server and agent on OrbStack, 300 connections trickling headers were all closed by 11 seconds on each listener while the agent's changes kept arriving, 800 concurrent 31-day reads got 620 answers and 180 immediate 503s with no errors, and a body sent a byte every 2 seconds got 408 at 60 seconds. The per-client limit on failed auth is left out: behind an ingress every client has the ingress's address, so it would let one client lock out every agent, and trusting `X-Forwarded-For` would let a client choose its address. Tokens are now at least 32 random bytes, which no rate of guessing reaches.
- Refuse an `http://` OIDC issuer off loopback. Done on the `fix/audit-reader-names` branch, for the endpoints discovery names as well, since an HTTPS issuer can name an HTTP token endpoint, which receives the client secret, or key set, which decides which tokens are believed, or userinfo endpoint, which receives the user's access token. Checked with the real server: a Dex on `http://127.0.0.1` still signs in, the same Dex by the machine's LAN address and `http://idp.example.com` are refused at startup before any request, and a loopback discovery document naming `http://idp.example.com/token` is refused.
- Add an idle timeout or a way to revoke sessions, so leaving a group takes effect before 12 hours. Done on the `fix/audit-reader-names` branch with an idle timeout: a session unused for an hour ends, and the hourly cleanup deletes it. Each read moves its last use to now, written at most once a minute so a busy user's reads don't each write. Sessions that existed before count as last used when they began. Someone who keeps using Tidemark after leaving a group still keeps that group until the 12 hours are up; no revocation endpoint was added. Checked with the real server and Dex: after sign-in, a session last used 59 minutes ago still reads and its last use moves to now, one used 30 seconds ago is not rewritten, one unused for 61 minutes gets 401 and the UI sends the user to sign in, and signing in again works. The migration ran on a database from an older build.
- Record 401 and 403 answers, including bad agent tokens. Done on the `fix/audit-reader-names` branch: a layer on both listeners logs every 401 and 403 with its listener, status, method and path (no query), and a bearer token as the first 12 hex characters of its SHA-256 so it can be matched against the teams or senders file. They are logged, not stored, because anyone can cause them and storing them would let a stranger fill the database. A signed-in reader's 403 was already in the read audit log. The agent's audit webhook already logged a wrong token. Checked with the real server, Dex and an agent on OrbStack: an agent with an unknown token logged 401s on `/v1/heartbeat`, one with another cluster's token logged 403s, a wrong MCP agent token and a read with no session logged 401s on `/v1/changes`, a non-admin opening Ask an agent logged a 403 on `/v1/agent-calls`, no token appeared in the log, and the right agent's image change was stored.
- Put `/v1/demo/replay` behind `require_reader` as well, in case `--demo` and sign-in are ever allowed together. Done on the `fix/audit-reader-names` branch: the replay route now runs through `require_reader` like every other read, so with sign-in on it would need a session and go in the read audit log. A test turns both on together and gets 401 without a session and 200 with one. Checked with the real server in `--demo`: the Replay screen loads on loopback, a request with `Host: tm.example.com` gets 403, and the CLI still refuses `--demo` with `--oidc-issuer`.
- Leave the version out of `/healthz` on the intake. Done on the `fix/audit-reader-names` branch: the intake answers `{"status":"ok"}` and nothing else, so a stranger can't read which release, and so which advisories, apply. The read listener keeps the version and `demo`, which the UI shows. Checked with the real server: the read listener answered `{"status":"ok","version":"0.1.0","demo":false}` and the intake `{"status":"ok"}`. The chart's probes, which use the intake port, still pass in `scripts/helm-test.sh`.
- Clamp future times in health reports and cap the number of clusters heartbeats can create. Done on the `fix/audit-reader-names` branch. A health report's time is cut to the time it arrived: one dated tomorrow would have stayed the workload's latest report, hiding every real one, until tomorrow. Heartbeats create at most 1,000 clusters, counted inside the store's write lock so heartbeats sent at once can't pass it; a new cluster past that gets 403 and known clusters keep beating. Checked with the real server and an agent on OrbStack: a failing report for `tm-clamp/web` dated tomorrow was stored at the time it arrived, and the agent's real affected and healthy reports a few seconds later ended its span. 1,100 heartbeats for made-up clusters, 64 at a time, left exactly 1,000 clusters, a second real agent got 403 naming the limit, and the first agent kept beating and storing real changes. A first version that checked before the write let 1,006 through under the same load.
- Add NetworkPolicies to both charts, pin base images by digest, and set `yanked = "deny"` in `deny.toml`. Done on the `fix/audit-reader-names` branch. The server chart's NetworkPolicy lets connections in only to the intake port, and the UI's with OIDC, and out only to DNS and `networkPolicy.egressPorts` (443 and 5432), so a server tricked into a request can't reach the node's metadata service on port 80 or other services in the cluster on their ports. The agent chart's lets none in and out only to DNS, the API server on 443 or 6443, and `serverUrl`'s port. Both are on by default and can be turned off. The Dockerfile pins every base image, and its syntax frontend, by digest, and `cargo deny` refuses yanked crates. `scripts/helm-test.sh` now checks the policies in kind, whose network plugin enforces them: a pod with no policy reaches a web server on port 80 in another namespace, and debug containers joining the server's and agent's network can't, while the agent still reaches the API server and the intake. With the policies deleted by hand afterwards, the same probe from both pods got through, so the block is the policies' doing. The pinned images built in the same run.
- Deny `aws:SecureTransport=false` on the SQS queues, consider a customer-managed key (the dead-letter queue keeps unredacted CloudTrail parameters for 14 days), and add `aws:SourceAccount` and `aws:SourceArn` to the forward role's trust. Done on the `fix/audit-reader-names` branch, except the key. Both queues now deny every request made without TLS, the dead-letter queue through a policy of its own, which it had none of. The forward role's trust lets EventBridge take it only with `aws:SourceAccount` set to the account and `aws:SourceArn` to that region's forward rule. The customer-managed key was considered and left out: the queues already carry SSE-SQS, and a key would only move the question of who may read the dead-letter queue from its IAM permissions to the key policy, at the cost of a key policy that EventBridge and the server both need. The README now says the dead-letter queue keeps unredacted parameters for 14 days and that `sqs:ReceiveMessage` on it should be as narrow as access to the trail. Checked against LocalStack: the module applied with the home region in eu-west-1 and us-east-1 forwarded, both queues stored the TLS-only deny and the role the scoped trust, and a write call put on us-east-1's bus was forwarded, queued and stored by a real server as "TerminateInstances in ec2" with its actor within a second. LocalStack's free version stores these policies without enforcing them, so the refusals themselves are AWS's to show.
- Check namespaced Secret access in `permissions::check`, which today asks only cluster-wide. Done on the `fix/audit-reader-names` branch. Unless Secret reads are already granted across the cluster, the agent asks for its rules in each namespace (`SelfSubjectRulesReview`) and reports `read secrets in <namespace>` where one grants get, list or watch on Secrets, wildcards included. Where the API server marks its answer incomplete, as a webhook authorizer can, it asks about each read in that namespace instead. Namespaces in `helm.namespaces` are skipped, since that access is chosen. The chart's ClusterRole gains list on namespaces for this; without it the agent still reports what it found cluster-wide and warns. A heartbeat carries at most 64 entries, the last saying how many more there were. Checked in kind with `scripts/helm-test.sh`: an agent with Helm reading in `shop` reports nothing, and after a Role granting get on Secrets in `ledger` it reports `read secrets in ledger` on the Sources list. A follow-up review of that change found four gaps, now fixed: the per-namespace check also reports writes on the watched types (`write deployments in <namespace>`), not only Secret reads; a namespace list or check that fails adds `could not check every namespace` instead of reading as clean; the Sources list drops entries for namespaces outside the reader's teams; and the Sources screen shows these entries whole instead of splitting off the namespace. Checked again in kind: a Role in `ledger` granting get on Secrets and patch on Deployments shows as `write deployments in ledger` and `read secrets in ledger`.
- Terraform resources whose address contains "secret", "password" or "token" lose their action in the diff, because the redactor treats `path` as a naming key. This loses information rather than leaking it. Done on the `fix/audit-reader-names` branch. The Terraform handler builds its diff itself, from each resource's address and one of four action words, so it no longer passes that diff through the general rules: each address goes through the free-text rules alone, which still mask a token in a `for_each` key, and the action stays. Changes sent to `/v1/events` with source `terraform` keep the full rules, since their diffs could hold anything. Checked with a real plan from Terraform 1.x, applied locally, with `terraform_data.db_password` and `terraform_data.api_token_rotation`: both now show "updated", and the sensitive variable's value, in the plan file, never reached the database.

## 8. Assumptions and open questions

- **One trust domain or many?** H2 and M3 assume an install serves several teams that don't trust each other's clusters, accounts and projects, as the teams file suggests. The senders file now gives each cluster, CI job and GitLab hook its own secret; the shared flags remain for an install that is one trust domain.
- **TLS in front of the intake.** The install guide puts both listeners behind an Ingress with an ACM certificate and says not to expose the intake port otherwise. Nothing in the server enforces that; the agent refuses plain HTTP off its cluster (M1).
- **Loopback behind a proxy.** Without sign-in, anything that forwards remote traffic to 127.0.0.1 and rewrites Host to `localhost` sees everything. The docs should say this isn't supported.
- **Team redaction rules.** design.md promises that teams can add their own masking rules. Only the built-in rules exist today.
- **"With the answer."** design.md says every signed-in request is recorded with its answer. Only agents' answers are kept, up to 128 KiB.
- **The audit webhook** on the agent isn't wired into the chart yet, so its exposure depends on how operators deploy it.
- **Debug builds** serve the UI from disk, and the `..` check in `ui.rs` splits on `/` only. Release builds embed the files. Not checked on Windows.
- **Extra permissions on Sources** that the agent has across the cluster are shown to teams that cover only some namespaces of it. Entries for one namespace, such as `read secrets in ledger`, are shown only to teams that cover that namespace.

## 9. Residual risk and follow-ups

| Risk | Decision | Owner | Revisit |
| --- | --- | --- | --- |
| H1 env values stored | Fixed | Maintainers | Done |
| H2 shared ingest token | Fixed with per-cluster tokens; the shared token stays for one trust domain and warns | Maintainers | Remove the shared token at v1.0 |
| M1 plain-HTTP tokens | Fixed in the agent; TLS in front of the intake is a documented requirement | Maintainers | If the server serves TLS itself |
| M2 forged CloudTrail events | Fixed | Maintainers | Done |
| M3 shared GitLab and Terraform secrets | Fixed with the senders file; claimed actors within a sender's own part remain | Maintainers | CI OIDC tokens if teams ask |
| M4 unbounded reads | Fixed | Maintainers | Done |
| M5 login rows | Fixed | Maintainers | Done |
| M6 audit fails open | Fixed | Maintainers | Done |
| M7 untrusted text to models | Fixed in `tm mcp`; a model can still be steered by what it reads | Agent owners | Limit agents' other tools |
| M8 GitHub budget | Accepted with the install guide's IP allow-list | Maintainers | When a per-peer share lands |
| L1 audit names | Fixed | Maintainers | Done |
| L3 logout origin | Fixed | Maintainers | Done |
| L4 callback text | Fixed | Maintainers | Done |
| L5 security headers | Fixed | Maintainers | Done |
| L6 Argo CD actor and Events | Documented; operators keep patch on Applications and create on Events narrow | Operators | Check the claim against the audit log if teams ask |
| L7 Helm namespaces and agent memory | Fixed | Maintainers | Done |
| L8 unpinned actions | Fixed | Maintainers | Done |
| L9 PagerDuty replays | Fixed | Maintainers | Done |
| L10 NUL in ARN | Fixed | Maintainers | Done |
| L11 Slack links | Fixed | Maintainers | Done |
| Hardening | Fix when convenient, most are small | Maintainers | v1.0 |

## What the reviewers need

- The code at the `v0.3.0` tag, and this file.
- `just check` runs every test and lint. `tidemark --demo` starts a server on loopback with a sample incident and no setup.
- `scripts/kind-test.sh` and `scripts/helm-test.sh` install both charts in kind and check what each component may do.
- The install guide, [Install on EKS](guide/install/eks.md), describes the deployment we expect: both listeners behind an Ingress with TLS, OIDC sign-in, the agent chart per cluster.
- Areas we would most like a second look at: the redactor and every path into storage, team scope on each read route, the OIDC flow, the Helm Secret reader, and `tm mcp`.
