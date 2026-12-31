#!/usr/bin/env bash
# Installs the server and agent charts from deploy/helm into a kind cluster,
# with images built from this checkout, and checks that a Deployment change
# reaches the server and the Sources list shows the cluster, and that an
# agent given more than it needs says so.
#
# Needs kind, kubectl, helm, docker, curl and python3. Set KEEP_CLUSTER=1 to
# keep the cluster.
set -euo pipefail

cd "$(dirname "$0")/.."
name=tidemark-helm-test
port=7898
ns=tidemark
pids=()

# shellcheck disable=SC2329 # called by the EXIT trap
cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  if [[ -z "${KEEP_CLUSTER:-}" ]]; then kind delete cluster --name "$name" >/dev/null 2>&1 || true; fi
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  kubectl -n "$ns" get pods -o wide >&2 || true
  echo "--- server log" >&2; kubectl -n "$ns" logs statefulset/tidemark --tail=50 >&2 || true
  echo "--- agent log" >&2; kubectl -n "$ns" logs deployment/tidemark-agent --tail=50 >&2 || true
  exit 1
}

for tool in kind kubectl helm docker curl python3; do
  command -v "$tool" >/dev/null || { echo "helm-test needs $tool on PATH" >&2; exit 1; }
done

docker build --target server -t tidemark:helm-test .
docker build --target agent -t tidemark-agent:helm-test .

kind create cluster --name "$name" --wait 120s
kubectl config use-context "kind-$name" >/dev/null
kind load docker-image --name "$name" tidemark:helm-test tidemark-agent:helm-test

kubectl create namespace "$ns"
token=$(openssl rand -hex 32)
kubectl -n "$ns" create secret generic tidemark-ingest --from-literal=token="$token"
kubectl -n "$ns" create secret generic tidemark-hmac --from-literal=key="$(openssl rand -hex 32)"
# The server knows the agent's token only by its hash, bound to the cluster.
cluster_tokens=$(printf 'clusters:\n  - name: kind\n    token_sha256: %s\n' \
  "$(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)")
unset token

helm install tidemark deploy/helm/tidemark --namespace "$ns" --wait --timeout 3m \
  --set image.repository=tidemark,image.tag=helm-test \
  --set-string clusterTokens="$cluster_tokens" ||
  fail "the server chart did not become ready"
echo "PASS: the server chart installed and is ready"

helm install tidemark-agent deploy/helm/tidemark-agent --namespace "$ns" --wait --timeout 3m \
  --set image.repository=tidemark-agent,image.tag=helm-test \
  --set cluster=kind,serverUrl="http://tidemark.$ns.svc:7801" \
  --set ingestToken.existingSecret=tidemark-ingest,hmacKey.existingSecret=tidemark-hmac ||
  fail "the agent chart did not become ready"
echo "PASS: the agent chart installed and is ready"

sa="system:serviceaccount:$ns:tidemark-agent"
[[ $(kubectl auth can-i get secrets --as="$sa" --all-namespaces) == no ]] ||
  fail "the agent's ServiceAccount can read Secrets"
[[ $(kubectl auth can-i update deployments --as="$sa" --all-namespaces) == no ]] ||
  fail "the agent's ServiceAccount can write Deployments"

# Without sign-in the read API answers only inside the pod, as the chart's
# notes say: reach it through a port-forward.
kubectl -n "$ns" port-forward statefulset/tidemark "$port:7800" >/dev/null 2>&1 &
pids+=($!)
disown
for _ in $(seq 30); do
  curl -fsS "http://127.0.0.1:$port/healthz" >/dev/null 2>&1 && break
  sleep 1
done

# Wait for the agent's first heartbeat, so the change comes after its baseline.
for _ in $(seq 60); do
  kubectl -n "$ns" logs deployment/tidemark-agent 2>/dev/null | grep '"message":"listed"' |
    grep -q '"kind":"Deployment"' && break
  sleep 1
done

kubectl create deployment payments --image=registry.k8s.io/pause:3.9
kubectl set image deployment/payments pause=registry.k8s.io/pause:3.10
want='Deployment default/payments: image registry.k8s.io/pause:3.9 → registry.k8s.io/pause:3.10'
seen() {
  curl -fsS "http://127.0.0.1:$port/v1/changes?since=10m&source=kubernetes" 2>/dev/null |
    python3 -c 'import json, sys
sys.exit(0 if any(c["summary"] == sys.argv[1] for c in json.load(sys.stdin)["changes"]) else 1)' "$want"
}
for _ in $(seq 30); do
  seen && break
  sleep 1
done
seen || fail "no change reading \"$want\" within 30 seconds"
echo "PASS: a change in the cluster reached the server"

rows=$(curl -fsS "http://127.0.0.1:$port/v1/sources" | python3 -c 'import json, sys
print(" ".join("%s:offline=%s" % (r.get("name"), r["offline"]) for r in json.load(sys.stdin)["sources"]))')
[[ $rows == *"kind:offline=False"* ]] || fail "the Sources list doesn't show the cluster online: $rows"
echo "PASS: the Sources list shows the cluster"
extra() {
  curl -fsS "http://127.0.0.1:$port/v1/sources" | python3 -c 'import json, sys
rows = [r for r in json.load(sys.stdin)["sources"] if r.get("name") == "kind"]
print(",".join(rows[0].get("extra_permissions", ["unchecked"])) if rows else "no row")'
}
[[ -z $(extra) ]] || fail "the chart's agent reports permissions beyond reading: $(extra)"
echo "PASS: the agent reports no permissions beyond reading"

# Grant more than the agent needs: after a restart it must say so.
kubectl create clusterrolebinding tidemark-agent-edit --clusterrole=edit --serviceaccount="$ns:tidemark-agent"
kubectl -n "$ns" rollout restart deployment/tidemark-agent
kubectl -n "$ns" rollout status deployment/tidemark-agent --timeout=2m || fail "the agent did not restart"
for _ in $(seq 30); do
  [[ $(extra) == *"patch deployments.apps"*"get secrets"* ]] && break
  sleep 1
done
[[ $(extra) == *"patch deployments.apps"*"get secrets"* ]] ||
  fail "the Sources list doesn't show the agent's extra permissions: $(extra)"
echo "PASS: the Sources list shows the agent's extra permissions"
