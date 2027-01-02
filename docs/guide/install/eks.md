# Install Tidemark on EKS

This page installs the Tidemark server and an agent on one EKS cluster, with the audit log and sign-in. The pages under **Connect sources** add CloudTrail, GitLab, GitHub and the rest, and [Watch another cluster](another-cluster.md) adds a second cluster. Each step ends with a way to check it worked, so stop at the first one that doesn't.

By the end you have:

- the server in the `tidemark` namespace, storing changes in SQLite on a 10 GiB volume, or in your own Postgres;
- an agent that watches the cluster and names who made each change from the EKS audit log;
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
git clone --branch v0.7.0 https://github.com/nathan-nunana/tidemark.git
cd tidemark
export TIDEMARK_VERSION=0.7.0
```

Each `vX.Y.Z` tag publishes `ghcr.io/nathan-nunana/tidemark:X.Y.Z` and `ghcr.io/nathan-nunana/tidemark-agent:X.Y.Z`. They are public and built for `linux/amd64`. To run on Graviton nodes, or to keep images in your own account, build both from the checkout and push them to ECR, where the nodes can pull them:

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

The name must match the agent's `cluster` in [step 3](#3-the-agent-and-the-audit-log). The example senders file explains the rest of it:

```yaml
{{#include ../../../deploy/senders.example.yaml}}
```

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

The chart gives the agent get, list and watch on the seven types it watches, on Argo CD's Applications for syncs, and on Events, which explain why a workload is unhealthy, plus list on namespaces, and nothing else: no Secrets, no Pods, and no writes. At startup the agent asks the API server whether it can do more, such as through a group binding a platform team added. If it can, it logs a warning that lists what, and the cluster's row on the Sources screen says so in orange. Take those permissions away from its service account. The check covers the whole cluster and each namespace, so a Role shows up too, such as `write deployments in ledger` or `read secrets in ledger`. Secret reads in the namespaces in `helm.namespaces` are left out, since those Secrets are read on purpose. If the agent can't check every namespace, the row says so and its log says why. A namespace outside a reader's teams isn't named to them.

Check it: on the Sources screen, `Kubernetes prod-eu-1` says **Yes** under "Names who", with "Audit log from CloudWatch Logs", and no warning. Then make a change and find it on the Changes screen with your IAM identity as the actor, usually within a minute:

```bash
kubectl -n default create deployment tidemark-check --image=registry.k8s.io/pause:3.10
kubectl -n default scale deployment tidemark-check --replicas=2
kubectl -n default delete deployment tidemark-check
```

The audit log reaches CloudWatch a little after the change, so the actor can show `unknown` for a few seconds before it fills in.

## 4. Sign-in and teams

Register Tidemark with your OIDC provider as a web application with the redirect URI `https://tidemark.example.com/auth/callback`, and ask it for the `groups` claim. Okta and Dex send groups only when the `groups` scope is asked for.

Write a teams file that maps your groups to what they may read, starting from the example. Cluster names are the agents' `cluster` values. Anyone in no team sees nothing, and `admins` see everything, including the read audit log.

```yaml
{{#include ../../../deploy/teams.example.yaml}}
```

```bash
kubectl -n tidemark create secret generic tidemark-oidc --from-literal=client-secret='<client secret>'
helm upgrade tidemark deploy/helm/tidemark -n tidemark --wait --reuse-values \
  --set oidc.enabled=true,oidc.issuer=https://login.example.com/,oidc.clientId=tidemark \
  --set oidc.existingSecret=tidemark-oidc,oidc.publicUrl=https://tidemark.example.com/ \
  --set oidc.scopes='openid\,email\,profile\,groups' \
  --set-file oidc.teams=teams.yaml
```

With sign-in on, the server listens on all addresses and the Service gains an `http` port. Put the UI behind TLS with an Ingress. This one also exposes the intake on its own hostname, for other clusters and for webhooks:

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

## Next

- Connect the sources you use, starting with [CloudTrail](../sources/cloudtrail.md), [GitLab](../sources/gitlab.md) or [GitHub](../sources/github.md).
- [Watch another cluster](another-cluster.md).
- [Explain alerts](../alerts/alerts.md) with ranked causes.
