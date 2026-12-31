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
