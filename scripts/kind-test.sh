#!/usr/bin/env bash
# Runs tidemark-agent against a kind cluster as its own ServiceAccount, with
# the RBAC from the agent's Helm chart, and checks that an image change
# on a Deployment reaches the server within 30 seconds. The cluster posts its
# audit log to the agent, so the test also checks that the change names who
# made it and that a Secret change shows up without its value, and that a
# Deployment whose image cannot be pulled is reported failing with the reason.
#
# Needs kind, kubectl, helm, docker, cargo, curl, python3 and openssl. Set KEEP_CLUSTER=1 to
# keep the cluster.
set -euo pipefail

cd "$(dirname "$0")/.."
name=tidemark-kind-test
port=7899
audit_port=7900
token=kind-test-ingest-token-0123456789ab
audit_token=kind-test-audit-token-0123456789abc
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
  echo "--- stored Kubernetes changes: occurred_at raw_ref actor summary" >&2
  curl -fsS "http://127.0.0.1:$port/v1/changes?since=10m&source=kubernetes" 2>/dev/null |
    python3 -c 'import json, sys
for c in json.load(sys.stdin)["changes"]:
    print(c["occurred_at"], c["raw_ref"], c["actor"], c["summary"])' >&2 || true
  echo "--- API server audit webhook errors" >&2
  docker exec "$name-control-plane" sh -c 'crictl logs $(crictl ps -q --name kube-apiserver) 2>&1' |
    grep -iE 'audit|webhook' | tail -20 >&2 || true
  exit 1
}

for tool in kind kubectl helm docker cargo curl python3 openssl; do
  command -v "$tool" >/dev/null || { echo "kind-test needs $tool on PATH" >&2; exit 1; }
done

cargo build --locked -p tidemark-server -p tidemark-agent

# The API server posts audit events to the agent on the host. Docker Desktop
# names the host; on Linux it's the gateway of kind's Docker network.
if [[ $(uname) == Darwin ]]; then
  host=host.docker.internal
else
  docker network inspect kind >/dev/null 2>&1 || docker network create kind >/dev/null
  host=$(docker network inspect kind -f '{{range .IPAM.Config}}{{.Gateway}} {{end}}' |
    tr ' ' '\n' | grep -m1 '\.')
fi
[[ -n $host ]] || fail "could not find the address the API server reaches this host at"
echo "audit webhook: https://$host:$audit_port/audit"
mkdir "$work/audit"
# The API server sends the webhook's token only over TLS, so the intake
# serves a self-signed certificate for the address the API server dials.
if [[ $host =~ ^[0-9.]+$ ]]; then san="IP:$host"; else san="DNS:$host"; fi
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=tidemark-agent" \
  -addext "subjectAltName=$san" -keyout "$work/tls.key" -out "$work/tls.crt" 2>/dev/null
# Like EKS: Secrets and ConfigMaps at Metadata level, other writes with bodies.
cat >"$work/audit/policy.yaml" <<POLICY
apiVersion: audit.k8s.io/v1
kind: Policy
omitStages: [RequestReceived, ResponseStarted]
rules:
  - level: Metadata
    resources:
      - group: ""
        resources: [secrets, configmaps]
  - level: RequestResponse
    verbs: [create, update, patch, delete]
    resources:
      - group: ""
      - group: apps
      - group: autoscaling
  - level: None
POLICY
cat >"$work/audit/webhook.yaml" <<WEBHOOK
apiVersion: v1
kind: Config
clusters:
  - name: tidemark-agent
    cluster:
      server: "https://$host:$audit_port/audit"
      certificate-authority-data: $(base64 <"$work/tls.crt" | tr -d '\n')
users:
  - name: kube-apiserver
    user: { token: $audit_token }
contexts:
  - name: audit
    context: { cluster: tidemark-agent, user: kube-apiserver }
current-context: audit
WEBHOOK
cat >"$work/kind.yaml" <<KIND
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
nodes:
  - role: control-plane
    extraMounts:
      - hostPath: $work/audit
        containerPath: /etc/kubernetes/audit
        readOnly: true
    kubeadmConfigPatches:
      - |
        kind: ClusterConfiguration
        apiServer:
          extraArgs:
            audit-policy-file: /etc/kubernetes/audit/policy.yaml
            audit-webhook-config-file: /etc/kubernetes/audit/webhook.yaml
            audit-webhook-batch-max-wait: 1s
          extraVolumes:
            - name: audit
              hostPath: /etc/kubernetes/audit
              mountPath: /etc/kubernetes/audit
              readOnly: true
              pathType: DirectoryOrCreate
KIND
kind create cluster --name "$name" --config "$work/kind.yaml" --wait 120s
kubectl config use-context "kind-$name" >/dev/null
kubectl create namespace tidemark
helm template tidemark-agent deploy/helm/tidemark-agent --namespace tidemark \
  --set cluster=kind,serverUrl=http://unused,ingestToken.existingSecret=unused,hmacKey.existingSecret=unused \
  --show-only templates/rbac.yaml | kubectl apply -f -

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

KUBECONFIG="$work/kubeconfig" RUST_LOG=info,tidemark_agent::audit=debug,tidemark_agent::audit_source=debug target/debug/tidemark-agent --server-url "http://127.0.0.1:$port" \
  --ingest-token "$token" --cluster kind --hmac-key "$(openssl rand -hex 32)" \
  --audit-listen "0.0.0.0:$audit_port" --audit-token "$audit_token" \
  --audit-tls-cert "$work/tls.crt" --audit-tls-key "$work/tls.key" >"$work/agent.log" 2>&1 &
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

# Prints the actor of the change whose summary is $1, if it's stored.
actor_of() {
  curl -fsS "http://127.0.0.1:$port/v1/changes?since=10m&source=kubernetes" |
    python3 -c 'import json, sys
for c in json.load(sys.stdin)["changes"]:
    if c["summary"] == sys.argv[1]:
        print(c["actor"])
        break' "$1"
}

found=
for _ in $(seq 30); do
  [[ -n $(actor_of "$want") ]] && { found=1; break; }
  sleep 1
done
[[ -n $found ]] || fail "no change reading \"$want\" within 30 seconds"
echo "PASS: the rollout reached the server"

# kind's admin kubeconfig signs in as kubernetes-admin.
for _ in $(seq 30); do
  [[ $(actor_of "$want") == kubernetes-admin ]] && break
  sleep 1
done
[[ $(actor_of "$want") == kubernetes-admin ]] ||
  fail "the rollout's actor is \"$(actor_of "$want")\", not kubernetes-admin, after 30 seconds"
echo "PASS: the rollout names who made it"

# A scale writes through the scale subresource, whose response carries no
# managed fields, so it needs its own proof that it wrote.
kubectl scale deployment/payments --replicas=2
scaled='Deployment default/payments: replicas 1 → 2'
for _ in $(seq 30); do
  [[ $(actor_of "$scaled") == kubernetes-admin ]] && break
  sleep 1
done
[[ $(actor_of "$scaled") == kubernetes-admin ]] ||
  fail "the scale's actor is \"$(actor_of "$scaled")\", not kubernetes-admin, after 30 seconds"
echo "PASS: the scale names who made it"

kubectl create secret generic tidemark-test --from-literal=password=kind-test-secret-value
secret='Secret default/tidemark-test: created'
for _ in $(seq 30); do
  [[ $(actor_of "$secret") == kubernetes-admin ]] && break
  sleep 1
done
[[ $(actor_of "$secret") == kubernetes-admin ]] || fail "no change reading \"$secret\" within 30 seconds"
if curl -fsS "http://127.0.0.1:$port/v1/changes?since=10m" | grep -q kind-test-secret-value; then
  fail "a Secret value reached the server"
fi
echo "PASS: the Secret change reached the server without its value"

# The agent's heartbeats say it reads the audit log, so its cluster names who.
names_who=$(curl -fsS "http://127.0.0.1:$port/v1/sources" | python3 -c 'import json, sys
rows = [r for r in json.load(sys.stdin)["sources"] if r["source"] == "kubernetes"]
print(" ".join("%s=%s" % (r.get("name"), r["names_who"]) for r in rows))')
[[ $names_who == *"=True"* ]] || fail "the Sources list doesn't say the cluster names who: $names_who"
echo "PASS: the Sources list says the cluster names who"

# A Deployment whose image can't be pulled fails, and its health says why.
kubectl create deployment broken --image=registry.invalid/tidemark/missing:1
broken_health() {
  curl -fsS "http://127.0.0.1:$port/v1/health-spans?since=10m" | python3 -c 'import json, sys
spans = [s for s in json.load(sys.stdin)["spans"] if s["workload"] == "broken"]
print("%s|%s" % (spans[-1]["status"], spans[-1]["text"]) if spans else "none")'
}
for _ in $(seq 90); do
  [[ $(broken_health) == failing*[Pp]ull* ]] && break
  sleep 1
done
[[ $(broken_health) == failing*[Pp]ull* ]] ||
  fail "the broken Deployment's health is \"$(broken_health)\", not failing with a pull error, after 90 seconds"
echo "PASS: a Deployment that can't pull its image is failing, with the reason"

# A one-replica rollout stuck on an image that can't be pulled is affected
# while the old pod still serves. The new pod counts as updated as soon as
# it exists, so only the old pod shows the rollout isn't done.
kubectl create deployment stuck --image=registry.k8s.io/pause:3.10
kubectl rollout status deployment/stuck --timeout=90s || fail "the stuck Deployment did not start"
kubectl set image deployment/stuck pause=registry.invalid/tidemark/missing:1
stuck_health() {
  curl -fsS "http://127.0.0.1:$port/v1/health-spans?since=10m" | python3 -c 'import json, sys
spans = [s for s in json.load(sys.stdin)["spans"] if s["workload"] == "stuck"]
print("%s|%s" % (spans[-1]["status"], spans[-1]["text"]) if spans else "none")'
}
for _ in $(seq 90); do
  [[ $(stuck_health) == "affected|1 of 1 ready, 1 old pod still serving: "*[Pp]ull* ]] && break
  sleep 1
done
[[ $(stuck_health) == "affected|1 of 1 ready, 1 old pod still serving: "*[Pp]ull* ]] ||
  fail "the stuck rollout's health is \"$(stuck_health)\", not affected with the old pod serving, after 90 seconds"
echo "PASS: a one-replica rollout stuck on its image is affected while the old pod serves"
