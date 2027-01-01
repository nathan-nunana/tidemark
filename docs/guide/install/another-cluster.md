# Watch another cluster

Each cluster you watch runs its own agent, which sends to the intake over HTTPS. In that cluster, create the same two Secrets with a new ingest token and a new HMAC key, add the token's hash to `senders.yaml` under that cluster's name, and upgrade the server with the file. Then repeat [step 3 of the EKS install](eks.md#3-the-agent-and-the-audit-log) with that cluster's name, log group and role, and the intake's address:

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

## A cluster that isn't on EKS

On a cluster whose control plane you run, such as kubeadm or k3s, there is no CloudWatch log group. Instead the API server posts audit events to the agent as its audit webhook. The API server sends the webhook's token only over TLS, and it runs on the node's network, where Service names don't resolve. So the agent gets a Service with a fixed IP from the cluster's Service range, and a certificate for that IP. This example uses `10.96.0.90`; pick a free address in your cluster's range.

Make the certificate and the token, and store both in the agent's namespace:

```bash
openssl req -x509 -newkey rsa:2048 -nodes -days 365 -subj "/CN=tidemark-agent" \
  -addext "subjectAltName=IP:10.96.0.90" -keyout tls.key -out tls.crt
audit_token=$(openssl rand -hex 32)
kubectl -n tidemark create secret tls tidemark-audit-tls --cert=tls.crt --key=tls.key
kubectl -n tidemark create secret generic tidemark-audit --from-literal=token="$audit_token"
```

Install the agent as above, with these values in place of `auditLogGroup` and the service account annotation:

```bash
  --set auditWebhook.enabled=true,auditWebhook.service.clusterIP=10.96.0.90 \
  --set auditWebhook.token.existingSecret=tidemark-audit,auditWebhook.tls.existingSecret=tidemark-audit-tls
```

Write the webhook config, with the certificate as its authority and the token as its user, and copy it to `/etc/kubernetes/audit/webhook.yaml` on each control-plane node:

```bash
cat > webhook.yaml <<WEBHOOK
apiVersion: v1
kind: Config
clusters:
  - name: tidemark-agent
    cluster:
      server: https://10.96.0.90:7900/audit
      certificate-authority-data: $(base64 < tls.crt | tr -d '\n')
users:
  - name: kube-apiserver
    user: { token: $audit_token }
contexts:
  - name: audit
    context: { cluster: tidemark-agent, user: kube-apiserver }
current-context: audit
WEBHOOK
unset audit_token
```

Copy this audit policy beside it as `policy.yaml`. The agent needs writes logged at `RequestResponse` level to match each audit event to a change. Secrets and ConfigMaps are logged at `Metadata` level, as on EKS, which records who changed them but not their contents:

```yaml
apiVersion: audit.k8s.io/v1
kind: Policy
omitStages: [RequestReceived, ResponseStarted]
rules:
  - level: Metadata
    resources:
      - group: ""
        resources: [secrets, configmaps]
  # Only the kinds the agent reads, so no credential-bearing subresource, such as
  # serviceaccounts/token, is ever sent with its response.
  - level: RequestResponse
    verbs: [create, update, patch, delete]
    resources:
      - group: ""
        resources: [services, nodes]
      - group: apps
        resources: [deployments, deployments/scale, statefulsets, statefulsets/scale, daemonsets]
      - group: autoscaling
        resources: [horizontalpodautoscalers]
  - level: None
```

Then start the API server with `--audit-policy-file=/etc/kubernetes/audit/policy.yaml` and `--audit-webhook-config-file=/etc/kubernetes/audit/webhook.yaml`, and mount that directory into its pod. On kubeadm both go under `apiServer` in the `ClusterConfiguration`, as `extraArgs` and `extraVolumes`.

The chart's NetworkPolicy lets any address reach the webhook's port, which the token and TLS still guard. To keep pods out, set `auditWebhook.allowFrom` to an `ipBlock` for each control-plane node's IP. Most network plugins always let the node a pod runs on reach it, so an API server on the agent's own node gets through either way. The agent reads the certificate when it starts, so restart it after you renew the certificate.

Check it: change a Deployment with `kubectl`, and within a few seconds **Changes** names you as the actor. **Sources** shows `Yes` and "Audit log webhook" for the cluster.
