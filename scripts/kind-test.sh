#!/usr/bin/env bash
# Runs tidemark-agent against a kind cluster as its own ServiceAccount, with
# the RBAC from deploy/kubernetes/agent.yaml, and checks that an image change
# on a Deployment reaches the server within 30 seconds.
#
# Needs kind, kubectl, docker and cargo. Set KEEP_CLUSTER=1 to keep the cluster.
set -euo pipefail

cd "$(dirname "$0")/.."
name=tidemark-kind-test
port=7899
token=kind-test-ingest-token
work=$(mktemp -d)
pids=()

# shellcheck disable=SC2329 # called by the EXIT trap
cleanup() {
  for pid in "${pids[@]}"; do kill "$pid" 2>/dev/null || true; done
  if [[ -z "${KEEP_CLUSTER:-}" ]]; then kind delete cluster --name "$name" >/dev/null 2>&1 || true; fi
  rm -rf "$work"
}
trap cleanup EXIT

fail() {
  echo "FAIL: $*" >&2
  echo "--- agent log" >&2; cat "$work/agent.log" >&2 || true
  echo "--- server log" >&2; cat "$work/server.log" >&2 || true
  exit 1
}

for tool in kind kubectl docker cargo curl; do
  command -v "$tool" >/dev/null || { echo "kind-test needs $tool on PATH" >&2; exit 1; }
done

cargo build --locked -p tidemark-server -p tidemark-agent
kind create cluster --name "$name" --wait 120s
kubectl config use-context "kind-$name" >/dev/null
kubectl apply -f deploy/kubernetes/agent.yaml

sa=system:serviceaccount:tidemark:tidemark-agent
[[ $(kubectl auth can-i get secrets --as="$sa" --all-namespaces) == no ]] ||
  fail "the agent's ServiceAccount can read Secrets"
[[ $(kubectl auth can-i update deployments --as="$sa" --all-namespaces) == no ]] ||
  fail "the agent's ServiceAccount can write Deployments"

# A kubeconfig that authenticates as the agent's ServiceAccount.
kubectl config view --minify --raw -o jsonpath='{.clusters[0].cluster.certificate-authority-data}' |
  base64 --decode >"$work/ca.crt"
cat >"$work/kubeconfig" <<KUBECONFIG
apiVersion: v1
kind: Config
clusters:
  - name: kind
    cluster:
      server: $(kubectl config view --minify -o jsonpath='{.clusters[0].cluster.server}')
      certificate-authority: $work/ca.crt
users:
  - name: tidemark-agent
    user:
      token: $(kubectl -n tidemark create token tidemark-agent --duration=1h)
contexts:
  - name: kind
    context: { cluster: kind, user: tidemark-agent }
current-context: kind
KUBECONFIG

target/debug/tidemark --listen "127.0.0.1:$port" --database-url "sqlite://$work/tidemark.db?mode=rwc" \
  --ingest-token "$token" >"$work/server.log" 2>&1 &
pids+=($!)

KUBECONFIG="$work/kubeconfig" target/debug/tidemark-agent --server-url "http://127.0.0.1:$port" \
  --ingest-token "$token" --cluster kind --hmac-key "$(openssl rand -hex 32)" >"$work/agent.log" 2>&1 &
pids+=($!)

# Wait for the agent's baseline of Deployments, so the change isn't folded into it.
listed() { grep '"message":"listed"' "$work/agent.log" 2>/dev/null | grep -q '"kind":"Deployment"'; }
for _ in $(seq 60); do
  listed && break
  sleep 1
done
listed || fail "the agent never listed Deployments"

kubectl create deployment payments --image=registry.k8s.io/pause:3.9
kubectl set image deployment/payments pause=registry.k8s.io/pause:3.10
want='Deployment default/payments: image registry.k8s.io/pause:3.9 → registry.k8s.io/pause:3.10'

for _ in $(seq 30); do
  if curl -fsS "http://127.0.0.1:$port/v1/changes?since=10m&source=kubernetes" | grep -qF "$want"; then
    echo "PASS: the rollout reached the server"
    exit 0
  fi
  sleep 1
done
fail "no change reading \"$want\" within 30 seconds"
