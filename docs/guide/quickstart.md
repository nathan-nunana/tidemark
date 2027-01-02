# Quickstart

This page runs the demo incident in Docker, then has Tidemark watch a throwaway kind cluster on your machine. You need Docker, and for the second part [kind](https://kind.sigs.k8s.io/), `kubectl` and Helm 3.8 or later.

The images are built from the repository, so start with a checkout of the release:

```bash
git clone --branch v0.5.1 https://github.com/nathan-nunana/tidemark.git
cd tidemark
docker build --target server -t tidemark:local .
docker build --target agent -t tidemark-agent:local .
```

On an amd64 machine you can pull the public `ghcr.io/nathan-nunana/tidemark:0.5.1` and `ghcr.io/nathan-nunana/tidemark-agent:0.5.1` instead of building.

## See the demo

```bash
docker run --rm -p 127.0.0.1:7800:7800 tidemark:local --demo --listen 0.0.0.0:7800
```

Open http://localhost:7800. Use `localhost`, not the machine's address: until sign-in is set up, Tidemark only answers requests addressed to `localhost`.

The demo is a 30-minute checkout outage that ends when the server starts, and the two hours around it. It has two clusters, all eight sources, alerts from Alertmanager, Grafana and PagerDuty, a time when one cluster's agent was away, and the questions two people's agents asked. It lives in memory and takes no changes, so stopping the container throws it away.

- On **Replay**, press **Play** or drag the slider. Services turn red or orange while they are failing or affected, and markers on the timeline show each change and the alert.
- Stop at the alert. The panel lists the changes most likely to have caused it, each with the points every rule gave and why.
- **Changes** lists the same changes newest first, grouped so that a merge, its pipeline and the rollout it caused show as one change. It also shows a GitHub merge followed through Flux to its rollout, Helm upgrades that name which values changed but not to what, a change found late after the agent came back, and a Slack webhook in a commit message masked before it was stored.
- **Ask an agent** shows what the agents asked through `tm mcp` and what Tidemark answered. **Sources** shows each source and cluster, and whether it can say who made a change.

Stop it with Ctrl-C.

## Watch a kind cluster

Create a cluster and load the images into it:

```bash
kind create cluster --name tidemark
kind load docker-image --name tidemark tidemark:local tidemark-agent:local
```

The agent proves who it is with an ingest token, and the server keeps only the token's SHA-256 hash, bound to the cluster's name. The agent also needs a key for the hashes it keeps of ConfigMap values:

```bash
kubectl create namespace tidemark
token=$(openssl rand -hex 32)
kubectl -n tidemark create secret generic tidemark-ingest --from-literal=token="$token"
kubectl -n tidemark create secret generic tidemark-hmac --from-literal=key="$(openssl rand -hex 32)"
printf 'clusters:\n  - name: kind\n    token_sha256: %s\n' \
  "$(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)" > senders.yaml
unset token
```

Install the server, then the agent:

```bash
helm install tidemark deploy/helm/tidemark -n tidemark --wait \
  --set image.repository=tidemark,image.tag=local \
  --set-file senders=senders.yaml
helm install tidemark-agent deploy/helm/tidemark-agent -n tidemark --wait \
  --set image.repository=tidemark-agent,image.tag=local \
  --set cluster=kind,serverUrl=http://tidemark.tidemark.svc:7801 \
  --set ingestToken.existingSecret=tidemark-ingest,hmacKey.existingSecret=tidemark-hmac
```

The agent is ready once the server accepts it, so the second command fails if something is wrong; `kubectl -n tidemark logs deployment/tidemark-agent` says what. Without sign-in the UI only answers inside the server's pod, so open it through a port-forward:

```bash
kubectl -n tidemark port-forward statefulset/tidemark 7800
```

Open http://localhost:7800. **Sources** lists `Kubernetes kind`. Now change something:

```bash
kubectl create deployment web --image=registry.k8s.io/pause:3.9
kubectl set image deployment/web pause=registry.k8s.io/pause:3.10
```

Within a few seconds **Changes** shows `Deployment default/web: image registry.k8s.io/pause:3.9 → registry.k8s.io/pause:3.10`. The actor is `unknown`, because the watch API doesn't say who made a change; on EKS the agent reads the audit log to name them. **Replay** draws `web` on the map.

Now deploy something that can't start:

```bash
kubectl create deployment broken --image=registry.k8s.io/pause:no-such-tag
```

Within a minute **Replay** marks `broken` as failing, with the reason Kubernetes gave, such as `Failed to pull image "registry.k8s.io/pause:no-such-tag"`.

A rollout that gets stuck while the old pod still serves is affected rather than failing:

```bash
kubectl set image deployment/web pause=registry.k8s.io/pause:no-such-tag
```

`web` turns orange, with `1 of 1 ready, 1 old pod still serving` and the same reason.

When you're done, delete the cluster:

```bash
kind delete cluster --name tidemark
```

## Next

- [Install on EKS](install/eks.md) for your team, with sign-in and the audit log.
- Connect [CloudTrail](sources/cloudtrail.md), [GitLab](sources/gitlab.md) or [GitHub](sources/github.md), so changes outside the cluster join the rollouts they caused.
