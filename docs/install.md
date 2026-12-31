# Install Tidemark on EKS

This guide installs the Tidemark server and an agent on one EKS cluster, then connects CloudTrail, GitLab, GitHub and sign-in. A last section adds a second cluster. Each step ends with a way to check it worked, so stop at the first one that doesn't.

By the end you have:

- the server in the `tidemark` namespace, storing changes in SQLite on a 10 GiB volume, or in your own Postgres;
- an agent that watches the cluster and names who made each change from the EKS audit log;
- AWS write calls from CloudTrail, GitLab merges, pipelines and deployments, and GitHub pushes, merges, runs and deployments;
- sign-in through your OIDC provider, with each team seeing only its own clusters, namespaces, accounts and projects.

The examples use the cluster `prod-eu-1` in account `111122223333`, region `eu-west-1`, and the hostnames `tidemark.example.com` and `intake.tidemark.example.com`. Replace them with your own.

## Before you start

You need:

- `kubectl` pointed at the cluster, with rights to create namespaces, ClusterRoles and Secrets;
- Helm 3.8 or later, the AWS CLI, `eksctl`, Terraform 1.5 or later, and `openssl`;
- an IAM OIDC provider for the cluster, so pods can take IAM roles (`eksctl utils associate-iam-oidc-provider --cluster prod-eu-1 --approve`);
- the [AWS Load Balancer Controller](https://kubernetes-sigs.github.io/aws-load-balancer-controller/) and an ACM certificate for both hostnames, for the sign-in step;
- a default StorageClass, such as `gp3` from the EBS CSI driver.

The charts are in this repository, not in a chart repository, so check out the release you install:

```bash
git clone --branch v0.3.0 https://github.com/nathan-nunana/tidemark.git
cd tidemark
export TIDEMARK_VERSION=0.3.0
```

Each `vX.Y.Z` tag publishes `ghcr.io/nathan-nunana/tidemark:X.Y.Z` and `ghcr.io/nathan-nunana/tidemark-agent:X.Y.Z`. While the repository is private, so are the images. In that case, build both from the checkout and push them to ECR in the cluster's account, where the nodes can pull them:

```bash
export REGISTRY=111122223333.dkr.ecr.eu-west-1.amazonaws.com
aws ecr create-repository --repository-name tidemark
aws ecr create-repository --repository-name tidemark-agent
aws ecr get-login-password | docker login --username AWS --password-stdin "$REGISTRY"
docker build --platform linux/amd64 --target server -t "$REGISTRY/tidemark:$TIDEMARK_VERSION" --push .
docker build --platform linux/amd64 --target agent -t "$REGISTRY/tidemark-agent:$TIDEMARK_VERSION" --push .
```

Use `linux/arm64` for Graviton nodes. The commands below set `image.repository` on every install; with the public images, use `ghcr.io/nathan-nunana` as `REGISTRY`. Each chart's image tag defaults to its release, so build with the same `TIDEMARK_VERSION` as the checkout.

## 1. Secrets

Each cluster's agent proves who it is to the server with its own ingest token, and hashes ConfigMap values with a key that never leaves the cluster. Both come from Secrets, never from chart values. The server keeps only each token's SHA-256 hash, listed with the cluster it writes for, so a token taken from one cluster can't write changes for another:

Make every token and secret you choose random, as `openssl rand -hex 32` does below. The hashes in the senders and teams files are unsalted and sit in a ConfigMap, so anyone who can read it could guess a short or memorable token from its hash. The server, the agent and `tm` refuse tokens and secrets you choose that are shorter than 32 bytes; PagerDuty's signing secret and the OIDC client secret come from those services and aren't checked.

```bash
kubectl create namespace tidemark
token=$(openssl rand -hex 32)
kubectl -n tidemark create secret generic tidemark-ingest --from-literal=token="$token"
kubectl -n tidemark create secret generic tidemark-hmac --from-literal=key="$(openssl rand -hex 32)"
cat > senders.yaml <<EOF
clusters:
  - name: prod-eu-1
    token_sha256: $(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)
EOF
unset token
```

The name must match the agent's `cluster` in step 3. `deploy/senders.example.yaml` explains the file.

Keep the HMAC key the same for as long as the agent runs. A new key makes every ConfigMap look changed once.

## 2. The server

```bash
helm install tidemark deploy/helm/tidemark -n tidemark --wait \
  --set image.repository="$REGISTRY/tidemark" \
  --set-file senders=senders.yaml
```

The server runs as one pod. Without sign-in it serves the UI on the pod's loopback address only, because anyone who reaches it reads every change. Agents and webhooks reach it on the intake port, 7801, which takes changes and serves nothing that reads.

Check it: open the UI through a port-forward and browse to http://localhost:7800. The Changes screen is empty.

```bash
kubectl -n tidemark port-forward statefulset/tidemark 7800
```

To store changes in Postgres instead, create the database, put its URL in a Secret and name the Secret at install. Keep `sslmode=verify-full` so the server checks the database's certificate against public CAs. A database with a private CA, RDS among them, also needs `sslrootcert=` naming the CA file, which the chart doesn't mount yet; until it does, the server warns at startup about a database it can't verify. The server then runs the migrations itself and the pod has no volume. Choose before you install: data isn't copied from SQLite to Postgres.

```bash
kubectl -n tidemark create secret generic tidemark-postgres \
  --from-literal=url="postgres://tidemark:$PASSWORD@db.example.com:5432/tidemark?sslmode=verify-full"
helm install tidemark deploy/helm/tidemark -n tidemark --wait \
  --set image.repository="$REGISTRY/tidemark" \
  --set-file senders=senders.yaml \
  --set postgres.existingSecret=tidemark-postgres
```

Both charts install a NetworkPolicy, which takes effect where your network plugin enforces them (Calico, Cilium, and the VPC CNI with network policy turned on). The server takes connections only on its intake port, and the UI's with sign-in, and connects out only to DNS and TCP ports 443 and 5432. If your database listens on another port, add it: `--set 'networkPolicy.egressPorts={443,6432}'`. The agent takes none, and connects out only to DNS, the Kubernetes API on 443 or 6443, and the port in `serverUrl`. Set `networkPolicy.enabled=false` to leave them out, for example when traffic goes through a proxy.

## 3. The agent and the audit log

The agent reads the audit log from CloudWatch Logs to name who made each change. EKS writes its audit log nowhere else. Turn it on, which costs CloudWatch ingestion and storage for the log:

```bash
aws eks update-cluster-config --name prod-eu-1 \
  --logging '{"clusterLogging":[{"types":["audit"],"enabled":true}]}'
```

Give the agent's service account a role that may read that one log group:

```bash
cat > agent-logs.json <<'EOF'
{
  "Version": "2012-10-17",
  "Statement": [{
    "Effect": "Allow",
    "Action": "logs:FilterLogEvents",
    "Resource": "arn:aws:logs:eu-west-1:111122223333:log-group:/aws/eks/prod-eu-1/cluster:*"
  }]
}
EOF
aws iam create-policy --policy-name tidemark-agent-prod-eu-1 --policy-document file://agent-logs.json
eksctl create iamserviceaccount --cluster prod-eu-1 --namespace tidemark --name tidemark-agent \
  --role-name tidemark-agent-prod-eu-1 --role-only --approve \
  --attach-policy-arn arn:aws:iam::111122223333:policy/tidemark-agent-prod-eu-1
```

`--role-only` creates the role and leaves the service account to the chart. Install the agent:

```bash
helm install tidemark-agent deploy/helm/tidemark-agent -n tidemark --wait \
  --set image.repository="$REGISTRY/tidemark-agent" \
  --set cluster=prod-eu-1,serverUrl=http://tidemark.tidemark.svc:7801 \
  --set ingestToken.existingSecret=tidemark-ingest,hmacKey.existingSecret=tidemark-hmac \
  --set auditLogGroup=/aws/eks/prod-eu-1/cluster \
  --set serviceAccount.annotations."eks\.amazonaws\.com/role-arn"=arn:aws:iam::111122223333:role/tidemark-agent-prod-eu-1
```

The agent is ready once the server accepts its first heartbeat, so `--wait` fails if it can't reach the server or the server refuses its token. Its log says which.

The chart gives the agent get, list and watch on the seven types it watches, on Argo CD's Applications for syncs, and on Events, which explain why a workload is unhealthy, plus list on namespaces, and nothing else: no Secrets, no Pods, and no writes. At startup the agent asks the API server whether it can do more, such as through a group binding a platform team added. If it can, it logs a warning that lists what, and the cluster's row on the Sources screen says so in amber. Take those permissions away from its service account. The check covers the whole cluster and each namespace, so a Role shows up too, such as `write deployments in ledger` or `read secrets in ledger`. Secret reads in the namespaces in `helm.namespaces` are left out, since those Secrets are read on purpose. If the agent can't check every namespace, the row says so and its log says why. A namespace outside a reader's teams isn't named to them.

Check it: on the Sources screen, `Kubernetes prod-eu-1` says **Yes** under "Names who", with "Audit log from CloudWatch Logs", and no warning. Then make a change and find it on the Changes screen with your IAM identity as the actor, usually within a minute:

```bash
kubectl -n default create deployment tidemark-check --image=registry.k8s.io/pause:3.10
kubectl -n default scale deployment tidemark-check --replicas=2
kubectl -n default delete deployment tidemark-check
```

The audit log reaches CloudWatch a little after the change, so the actor can show `unknown` for a few seconds before it fills in.

## 4. CloudTrail

The server reads AWS write calls from an SQS queue that an EventBridge rule fills. The account needs a CloudTrail trail that is logging, because EventBridge only sees API calls while one is. Copy [`deploy/terraform/cloudtrail/example`](../deploy/terraform/cloudtrail/example/main.tf), set the home region to the cluster's region, add a `forward` module for every other region you use (include us-east-1, where IAM calls arrive), and apply it:

```bash
terraform init && terraform apply
aws iam create-policy --policy-name tidemark-cloudtrail \
  --policy-document "$(terraform output -raw reader_policy_json)"
eksctl create iamserviceaccount --cluster prod-eu-1 --namespace tidemark --name tidemark \
  --role-name tidemark-server --role-only --approve \
  --attach-policy-arn arn:aws:iam::111122223333:policy/tidemark-cloudtrail
```

The policy allows receive and delete on that queue and nothing else. The server takes its region from the pod, which IRSA sets to the cluster's region, so keep the queue there. Give the server the queue and the role:

```bash
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set cloudtrail.queueUrl="$(terraform output -raw queue_url)" \
  --set serviceAccount.annotations."eks\.amazonaws\.com/role-arn"=arn:aws:iam::111122223333:role/tidemark-server
```

To load the last 90 days of history at startup as well, add `cloudtrail:LookupEvents` from the module's `backfill_policy_json` output to the role, and set `cloudtrail.backfillRegions={eu-west-1,us-east-1}`.

Check it: tag any resource, such as `aws s3api put-bucket-tagging`, and the call shows up on the Changes screen within a minute with your ARN as the actor. The Sources screen lists the account.

## 5. Sign-in and teams

Register Tidemark with your OIDC provider as a web application with the redirect URI `https://tidemark.example.com/auth/callback`, and ask it for the `groups` claim. Okta and Dex send groups only when the `groups` scope is asked for.

Write a teams file that maps your groups to what they may read, starting from [`deploy/teams.example.yaml`](../deploy/teams.example.yaml). Cluster names are the agents' `cluster` values. Anyone in no team sees nothing, and `admins` see everything, including the read audit log.

```bash
kubectl -n tidemark create secret generic tidemark-oidc --from-literal=client-secret='<client secret>'
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set oidc.enabled=true,oidc.issuer=https://login.example.com/,oidc.clientId=tidemark \
  --set oidc.existingSecret=tidemark-oidc,oidc.publicUrl=https://tidemark.example.com/ \
  --set oidc.scopes='openid\,email\,profile\,groups' \
  --set-file oidc.teams=teams.yaml
```

With sign-in on, the server listens on all addresses and the Service gains an `http` port. Put the UI behind TLS with an Ingress. This one also exposes the intake on its own hostname, for other clusters and for GitLab:

```yaml
apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: tidemark
  namespace: tidemark
  annotations:
    alb.ingress.kubernetes.io/scheme: internal
    alb.ingress.kubernetes.io/target-type: ip
    alb.ingress.kubernetes.io/listen-ports: '[{"HTTPS":443}]'
    alb.ingress.kubernetes.io/certificate-arn: arn:aws:acm:eu-west-1:111122223333:certificate/<id>
    alb.ingress.kubernetes.io/healthcheck-path: /healthz
    alb.ingress.kubernetes.io/healthcheck-port: "7801"
spec:
  ingressClassName: alb
  rules:
    - host: tidemark.example.com
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service: { name: tidemark, port: { name: http } }
    - host: intake.tidemark.example.com
      http:
        paths:
          - path: /
            pathType: Prefix
            backend:
              service: { name: tidemark, port: { name: intake } }
```

`internal` keeps both on your network. GitLab.com can't reach an internal load balancer; if you use it, put the intake on a separate Ingress with `scheme: internet-facing`, and leave the UI internal. The intake only takes changes with the ingest token or the webhook secret, and serves nothing that reads. Point DNS for both hostnames at the load balancer.

The intake listener itself speaks plain HTTP, so anything that reaches it from outside the cluster must come through TLS, here the Ingress's certificate. Don't expose the intake port with a `LoadBalancer` or `NodePort` Service: tokens and webhook secrets would cross the network in the clear. The agent enforces its side: it sends only to an `https://` URL, or over plain HTTP to its own pod or a Service in its cluster named `<service>.<namespace>.svc` or `<service>.<namespace>.svc.cluster.local`, and it never follows a redirect.

Check it: browse to https://tidemark.example.com, sign in, and your name shows in the header. A user in a team limited to some namespaces sees only those on the Changes and Sources screens.

## 6. GitLab

Give each group's webhook a secret of its own, bound in `senders.yaml` to the paths it may send for, so one group's maintainers can't send merges into another's projects:

```bash
secret=$(openssl rand -hex 32)
cat >> senders.yaml <<EOF
gitlab:
  - name: payments
    secret_sha256: $(printf %s "$secret" | shasum -a 256 | cut -d' ' -f1)
    paths: [payments]
EOF
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set-file senders=senders.yaml
echo "$secret"; unset secret
```

In GitLab, add the webhook to the `payments` group under **Settings → Webhooks**, with:

- URL `https://intake.tidemark.example.com/v1/webhooks/gitlab`;
- the secret token the last command printed;
- the triggers **Merge request events**, **Pipeline events** and **Deployment events**.

Repeat for each other group, adding its entry under `gitlab:`. Check it: **Test → Merge request events** answers 202, and the Sources screen lists GitLab. A project outside the hook's paths answers 403. To link a rollout to its commit, set the annotation `tidemark.dev/revision` to the commit SHA on the Deployment, or tag images with the full 40-character SHA.

GitHub works the same way. Create a webhook secret and give it to the server:

```bash
kubectl -n tidemark create secret generic tidemark-github --from-literal=webhook-secret="$(openssl rand -hex 32)"
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set github.existingSecret=tidemark-github
kubectl -n tidemark get secret tidemark-github -o jsonpath='{.data.webhook-secret}' | base64 -d
```

In GitHub, add a webhook to each organization or repository you want, under **Settings → Webhooks**, with:

- payload URL `https://intake.tidemark.example.com/v1/webhooks/github` and content type `application/json`;
- the secret from the last command;
- the events **Pushes**, **Pull requests**, **Workflow runs** and **Deployment statuses**.

Tidemark checks each delivery's signature, but it has to read the body first, so anyone who reaches the intake can make it read up to its 64 MiB budget for GitHub and refuse deliveries while that lasts. If the intake faces the internet, allow `/v1/webhooks/github` only from the `hooks` ranges GitHub lists at `https://api.github.com/meta`, in the Ingress or a security group in front of it. A refused delivery can be sent again from **Recent Deliveries**.

Check it: GitHub's ping on saving the hook shows a green tick under **Recent Deliveries**, and the Sources screen lists GitHub. Give teams their repositories with `github:` in the teams file, as `gitlab:` does for GitLab.

## 7. Argo CD, Flux and Helm

The agent watches Argo CD's Applications on its own when the cluster serves them, and logs `Argo CD's Applications aren't served here` when it doesn't. A finished sync shows as a change in the namespace the app deploys to. Argo CD's tracking label or annotation on each resource it manages, which it adds by default, names the app, so a rollout that Argo CD wrote while a sync ran joins that sync. An agent started before Argo CD was installed finds it at its next restart.

The sync's actor is the user Argo CD names in the Application. Argo CD writes it when someone syncs through its UI, CLI or API, but anyone who can patch Applications can write any name there. For the name to mean anything, let only Argo CD's own service accounts patch Applications, and likewise keep `create` on Events to the cluster's controllers, since a Warning Event can mark a rolling-out workload affected.

Check it: sync an app, and the Changes screen shows `Synced <app> to <commit>` with the rollout it caused in the same change.

Flux works the same way: the agent watches Kustomizations when the cluster serves them, and logs `Flux's Kustomizations aren't served here` when it doesn't. A Kustomization that applies a new revision shows as `Applied <name> at <revision>` in its target namespace, with the rollouts it wrote and the GitHub or GitLab push of that commit in the same change. Flux labels what it applies, so nothing needs setting up.

Helm values diffs are off by default, because Helm keeps each release's values in a Secret and values can hold credentials. To turn them on for releases in some namespaces, list them:

```bash
helm upgrade tidemark-agent deploy/helm/tidemark-agent -n tidemark --wait --reuse-values \
  --set 'helm.namespaces={payments,search}'
```

This grants the agent get, list and watch on Secrets in those namespaces only. Kubernetes can't narrow that to Helm's Secrets, so the agent could read any Secret there; it lists only Secrets of type `helm.sh/release.v1` and decodes nothing else. The chart refuses `kube-system` and the agent's own namespace, whose Secrets hold controller and service account tokens. Pick namespaces where that is acceptable. A finished install, upgrade or rollback shows as `Upgraded <release> to revision <n> (<chart>)` in its namespace, and its diff shows the chart version and each values path that was added, removed or changed, never a value. Rollouts Helm wrote during it join it through Helm's annotations. Helm doesn't record who ran it, so the actor is `unknown`.

Check it: `helm upgrade` a release in one of those namespaces with `--set` on any value, and the Changes screen shows the upgrade with that path marked changed.

## 8. Terraform

CI posts each plan it applies, right after the apply succeeds. Give each team's CI a token of its own, bound in `senders.yaml` to the AWS accounts it applies to, so one team's job can't post an apply into another team's account:

```bash
token=$(openssl rand -hex 32)
cat >> senders.yaml <<EOF
terraform:
  - name: payments-infra
    token_sha256: $(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)
    aws_accounts: ["111122223333"]
    gitlab_paths: [payments/infra]
EOF
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set-file senders=senders.yaml
echo "$token"; unset token
```

Store the token as a masked CI variable, `TIDEMARK_TERRAFORM_TOKEN`, and add this after `terraform apply plan.tfplan` in GitLab CI:

```bash
terraform show -json plan.tfplan | curl --fail --silent --show-error \
  -H "Authorization: Bearer $TIDEMARK_TERRAFORM_TOKEN" -H 'Content-Type: application/json' \
  --data-binary @- --url-query "workspace=$(terraform workspace show)" \
  --url-query "aws_account=$AWS_ACCOUNT_ID" --url-query "commit=$CI_COMMIT_SHA" \
  --url-query "pipeline_url=$CI_PIPELINE_URL" --url-query "user=$GITLAB_USER_LOGIN" \
  https://intake.tidemark.example.com/v1/terraform/applies
```

`--url-query` needs curl 7.87 or later and encodes each value into the query string, while the plan is the body. Tidemark reads only each resource's address and actions from the plan, never attribute values, variables or outputs. Every value is optional: `aws_account` lets teams that cover that account see the apply, which otherwise only users who see everything do, and `pipeline_url` joins the apply to its GitLab pipeline. A plan that was never applied changed nothing, so don't send one.

Check it: the request answers 202 with `"accepted": 1`, and the apply shows on the Changes screen with the pipeline that ran it.

## 9. Service links

To draw what each service depends on as lines on the Replay map, and to let ranking favour changes to what an alerting service depends on, write a services file starting from [`deploy/services.example.yaml`](../deploy/services.example.yaml) and give it to the chart:

```bash
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set-file services=services.yaml
```

Names are the ones the map shows: a workload's `app.kubernetes.io/name` label, else its workload name, and an AWS resource's name. A dependency the map has no node for gets one. Check it: `GET /v1/service-links` lists the links.

A workload or AWS resource without an `app.kubernetes.io/name` label or a service tag can still count towards its service: list its name or ARN under that service's `resources`.

## 10. Alerts

To mark alerts on the Replay screen, create a token for Alertmanager or Grafana and give it to the server:

```bash
kubectl -n tidemark create secret generic tidemark-alerts --from-literal=token="$(openssl rand -hex 32)"
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set alerts.existingSecret=tidemark-alerts
```

In Alertmanager, add a receiver and route alerts to it. Mount the same Secret into Alertmanager's pod so the token stays out of its config:

```yaml
receivers:
  - name: tidemark
    webhook_configs:
      - url: https://intake.tidemark.example.com/v1/alerts
        send_resolved: true
        http_config:
          authorization:
            type: Bearer
            credentials_file: /etc/tidemark/token
```

In Grafana, add a **Webhook** contact point with that URL, method POST, and the token under **Authorization header credentials**, with scheme `Bearer`.

For PagerDuty, add a **Generic Webhook (v3)** under **Integrations → Generic Webhooks**, with the URL `https://intake.tidemark.example.com/v1/alerts/pagerduty`, the scope you want, and the events **incident.triggered**, **incident.resolved** and **incident.reopened**. Copy the signing secret PagerDuty shows once, and give it to the server:

```bash
kubectl -n tidemark create secret generic tidemark-pagerduty --from-literal=webhook-secret='<signing secret>'
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set pagerduty.existingSecret=tidemark-pagerduty
```

PagerDuty incidents carry no cluster or namespace, so only users who see everything see them until ranking maps services to teams. Name PagerDuty services as the map does to have their alerts land on the right node.

Tidemark reads the labels `cluster`, `namespace`, `service` (or `app_kubernetes_io_name`, or `app`), `aws_account` and `severity`. Add `cluster` with Prometheus's `external_labels`, because an alert without it is shown only to users who see everything. Check it: fire a test alert, and it shows on the Replay slider at its start time.

## 11. Ranking

While an alert fires, the Replay screen lists the changes most likely to have caused it, with the points each rule gave. The defaults need no setup. To tune them, start from [`deploy/ranking.example.yaml`](../deploy/ranking.example.yaml), add your CI roles to `automation_actors` so their changes don't count as a person's, and give it to the chart:

```bash
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set-file ranking=ranking.yaml
```

Check it: `GET /v1/alerts/{id}/causes` for an alert from `GET /v1/alerts` lists its causes with their reasons.

## 12. Notifications

To post each firing alert's likely causes to Slack, create an incoming webhook for the channel in a Slack app, under **Incoming Webhooks**, and give its URL to the server:

```bash
kubectl -n tidemark create secret generic tidemark-slack --from-literal=webhook-url='<webhook URL>'
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set slack.existingSecret=tidemark-slack
```

To add them as a note on each PagerDuty incident, create a REST API key under **Integrations → API Access Keys**, and name the PagerDuty user the notes are written as:

```bash
kubectl -n tidemark create secret generic tidemark-pagerduty-notes --from-literal=api-token='<API key>'
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set pagerduty.notes.existingSecret=tidemark-pagerduty-notes \
  --set pagerduty.notes.from=oncall@example.com
```

For an EU account, also set `pagerduty.notes.apiUrl=https://api.eu.pagerduty.com`. The channel and the incident see every alert's causes, whatever the teams file allows. Check it: fire a test alert, and the top 3 causes reach the channel within a minute. They are posted again at 5 and 15 minutes only when they change.

## 13. Agents through MCP

AI agents such as Claude Code, HolmesGPT or Cursor read changes and ranked causes through `tm mcp`, an MCP server that runs beside the agent and reads the API with its own token. It needs sign-in from step 5. Make a token for each agent, keep it where the agent runs, and add only its SHA-256 to the teams file with the teams it reads as:

```bash
TOKEN="$(openssl rand -hex 32)"
printf %s "$TOKEN" | shasum -a 256
```

```yaml
agents:
  - name: holmes
    token_sha256: <the SHA-256>
    teams: [payments]
```

Upgrade the server with the new teams file as in step 5. Then install `tm` where the agent runs, with `cargo install --path crates/tidemark-cli`, and add it to the agent's MCP settings. Most agents take this form:

```json
{
  "mcpServers": {
    "tidemark": {
      "command": "tm",
      "args": ["mcp"],
      "env": { "TIDEMARK_URL": "https://tidemark.example.com", "TIDEMARK_TOKEN": "<the token>" }
    }
  }
}
```

`tm changes` and `tm causes` read with the same token from a terminal, for example `tm changes --ns payments --since 2h`. An agent sees what its teams see and is never an admin. Check it: ask the agent which changes came before the last alert. Its answer names the changes Replay ranks first, and an admin sees the question, the reads it made and what each answered on the Ask an agent screen.

## Another cluster

Each cluster you watch runs its own agent, which sends to the intake over HTTPS. In that cluster, create the same two Secrets with a new ingest token and a new HMAC key, add the token's hash to `senders.yaml` under that cluster's name, and upgrade the server with the file. Then repeat step 3 with that cluster's name, log group and role, and the intake's address:

```bash
kubectl create namespace tidemark
token=$(openssl rand -hex 32)
kubectl -n tidemark create secret generic tidemark-ingest --from-literal=token="$token"
kubectl -n tidemark create secret generic tidemark-hmac --from-literal=key="$(openssl rand -hex 32)"
printf '  - name: prod-us-1\n    token_sha256: %s\n' "$(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)" >> senders.yaml
unset token
# Against the server's cluster:
helm upgrade tidemark deploy/helm/tidemark -n tidemark --reuse-values --set-file senders=senders.yaml
# Back in the new cluster:
helm install tidemark-agent deploy/helm/tidemark-agent -n tidemark --wait \
  --set image.repository="$REGISTRY/tidemark-agent" \
  --set cluster=prod-us-1,serverUrl=https://intake.tidemark.example.com \
  --set ingestToken.existingSecret=tidemark-ingest,hmacKey.existingSecret=tidemark-hmac \
  --set auditLogGroup=/aws/eks/prod-us-1/cluster \
  --set serviceAccount.annotations."eks\.amazonaws\.com/role-arn"=arn:aws:iam::111122223333:role/tidemark-agent-prod-us-1
```

The cluster's nodes must reach the intake's load balancer, through VPC peering or a transit gateway when the load balancer is internal. Add the cluster to the teams that should see it, and upgrade the server with the new teams file.

Check it: the Sources screen lists `Kubernetes prod-us-1` and doesn't call its agent offline.

## Upgrading from 0.1.0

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
- **One token per cluster.** The shared `ingestToken` still works, and the server warns while it is set. To give each cluster its own token, follow [Secrets](#1-secrets) and [Another cluster](#another-cluster).
- **NetworkPolicies.** Both charts now install one. If your database listens on a port other than 5432, or traffic goes through a proxy, set `networkPolicy.egressPorts` or `networkPolicy.enabled=false`.
- **CloudTrail.** Run `terraform apply` on `deploy/terraform/cloudtrail` again. The rules now match only AWS's own events, and the queues refuse requests without TLS.
- **GitLab.** Changes are now keyed by project path. A hook GitLab redelivers from before the upgrade is stored once more.
- **Env values stored by 0.1.0.** 0.1.0 stored a changed env value in a Deployment, StatefulSet or DaemonSet in plain text. 0.3.0 no longer does, but changes already stored keep what they hold. Delete those changes or let retention expire them.

Anyone signed in keeps their session until it has been unused for an hour. A sign-in that was waiting for the identity provider during the upgrade must start again.

## When something is wrong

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
