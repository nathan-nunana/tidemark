#!/usr/bin/env bash
# Installs the server and agent charts from deploy/helm into a kind cluster,
# with images built from this checkout, and checks that a Deployment change
# reaches the server, names who made it through the chart's audit webhook,
# and the Sources list shows the cluster, and that an agent given more than it
# needs says so.
#
# Needs kind, kubectl, helm, docker, curl, python3 and openssl. Set KEEP_CLUSTER=1 to
# keep the cluster.
set -euo pipefail

cd "$(dirname "$0")/.."
name=tidemark-helm-test
port=7898
ns=tidemark
# The agent's Service address, fixed so the API server's webhook config can
# name it: the API server runs on the node's network and can't look up names.
audit_ip=10.96.0.90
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
  kubectl -n "$ns" get pods -o wide >&2 || true
  echo "--- server log" >&2; kubectl -n "$ns" logs statefulset/tidemark --tail=50 >&2 || true
  echo "--- agent log" >&2; kubectl -n "$ns" logs deployment/tidemark-agent --tail=50 >&2 || true
  exit 1
}

for tool in kind kubectl helm docker curl python3 openssl; do
  command -v "$tool" >/dev/null || { echo "helm-test needs $tool on PATH" >&2; exit 1; }
done

docker build --target server -t tidemark:helm-test .
docker build --target agent -t tidemark-agent:helm-test .

# The API server posts audit events to the agent chart's Service, as a
# self-managed cluster would. Its certificate names the Service's IP.
mkdir "$work/audit"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj "/CN=tidemark-agent" \
  -addext "subjectAltName=IP:$audit_ip" -keyout "$work/tls.key" -out "$work/tls.crt" 2>/dev/null
audit_token=$(openssl rand -hex 32)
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
  - level: None
POLICY
cat >"$work/audit/webhook.yaml" <<WEBHOOK
apiVersion: v1
kind: Config
clusters:
  - name: tidemark-agent
    cluster:
      server: "https://$audit_ip:7900/audit"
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
kind load docker-image --name "$name" tidemark:helm-test tidemark-agent:helm-test

kubectl create namespace "$ns"
token=$(openssl rand -hex 32)
kubectl -n "$ns" create secret generic tidemark-ingest --from-literal=token="$token"
kubectl -n "$ns" create secret generic tidemark-hmac --from-literal=key="$(openssl rand -hex 32)"
# The server knows the agent's token only by its hash, bound to the cluster.
senders=$(printf 'clusters:\n  - name: kind\n    token_sha256: %s\n' \
  "$(printf %s "$token" | shasum -a 256 | cut -d' ' -f1)")
unset token
kubectl -n "$ns" create secret generic tidemark-audit --from-literal=token="$audit_token"
kubectl -n "$ns" create secret tls tidemark-audit-tls --cert="$work/tls.crt" --key="$work/tls.key"
unset audit_token

helm install tidemark deploy/helm/tidemark --namespace "$ns" --wait --timeout 3m \
  --set image.repository=tidemark,image.tag=helm-test \
  --set-string senders="$senders" ||
  fail "the server chart did not become ready"
echo "PASS: the server chart installed and is ready"

# Helm values diffs in shop: the agent may read Secrets there, on purpose.
kubectl create namespace shop
helm install tidemark-agent deploy/helm/tidemark-agent --namespace "$ns" --wait --timeout 3m \
  --set image.repository=tidemark-agent,image.tag=helm-test \
  --set cluster=kind,serverUrl="http://tidemark.$ns.svc:7801" \
  --set 'helm.namespaces={shop}' \
  --set ingestToken.existingSecret=tidemark-ingest,hmacKey.existingSecret=tidemark-hmac \
  --set auditWebhook.enabled=true,auditWebhook.service.clusterIP="$audit_ip" \
  --set auditWebhook.token.existingSecret=tidemark-audit,auditWebhook.tls.existingSecret=tidemark-audit-tls ||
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

# kind's kubeconfig signs in as kubernetes-admin, which the API server's audit
# event names and the agent's webhook passes on.
actor() {
  curl -fsS "http://127.0.0.1:$port/v1/changes?since=10m&source=kubernetes" 2>/dev/null |
    python3 -c 'import json, sys
print(next((c["actor"] for c in json.load(sys.stdin)["changes"] if c["summary"] == sys.argv[1]), ""))' "$want"
}
for _ in $(seq 30); do
  [[ $(actor) == kubernetes-admin ]] && break
  sleep 1
done
[[ $(actor) == kubernetes-admin ]] || fail "the change names $(actor), not kubernetes-admin, through the audit webhook"
echo "PASS: the chart's audit webhook names who made the change"

rows=$(curl -fsS "http://127.0.0.1:$port/v1/sources" | python3 -c 'import json, sys
print(" ".join("%s:offline=%s" % (r.get("name"), r["offline"]) for r in json.load(sys.stdin)["sources"]))')
[[ $rows == *"kind:offline=False"* ]] || fail "the Sources list doesn't show the cluster online: $rows"
how=$(curl -fsS "http://127.0.0.1:$port/v1/sources" | python3 -c 'import json, sys
print(next((r["how"] for r in json.load(sys.stdin)["sources"] if r.get("name") == "kind"), ""))')
[[ $how == "Audit log webhook" ]] || fail "the Sources list says \"$how\" for the cluster, not the audit webhook"
echo "PASS: the Sources list shows the cluster, named by the audit webhook"
extra() {
  curl -fsS "http://127.0.0.1:$port/v1/sources" | python3 -c 'import json, sys
rows = [r for r in json.load(sys.stdin)["sources"] if r.get("name") == "kind"]
print(",".join(rows[0].get("extra_permissions", ["unchecked"])) if rows else "no row")'
}
[[ -z $(extra) ]] || fail "the chart's agent reports permissions beyond reading: $(extra)"
echo "PASS: the agent reports no permissions beyond reading, Helm's Secrets in shop included"

# A Role that lets the agent read Secrets and change Deployments in one
# namespace only.
kubectl create namespace ledger
kubectl -n ledger create role secret-reader --verb=get --resource=secrets
kubectl -n ledger create role deployer --verb=patch --resource=deployments.apps
kubectl -n ledger create rolebinding tidemark-agent-secrets --role=secret-reader --serviceaccount="$ns:tidemark-agent"
kubectl -n ledger create rolebinding tidemark-agent-deploy --role=deployer --serviceaccount="$ns:tidemark-agent"
kubectl -n "$ns" rollout restart deployment/tidemark-agent
kubectl -n "$ns" rollout status deployment/tidemark-agent --timeout=2m || fail "the agent did not restart"
for _ in $(seq 30); do
  [[ $(extra) == "write deployments in ledger,read secrets in ledger" ]] && break
  sleep 1
done
[[ $(extra) == "write deployments in ledger,read secrets in ledger" ]] ||
  fail "the Sources list doesn't show what a Role grants in one namespace: $(extra)"
echo "PASS: the Sources list shows the writes and Secret access a Role grants in one namespace"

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

# The agent is ready only once the server accepts its heartbeat, so an
# upgrade that breaks it fails Helm's wait instead of reporting success: a
# URL the agent refuses, and a server it can't reach.
for bad in "http://tidemark.$ns:7801" "http://tidemark.$ns.svc:7899"; do
  if helm upgrade tidemark-agent deploy/helm/tidemark-agent --namespace "$ns" --reuse-values \
    --set serverUrl="$bad" --wait --timeout 45s >/dev/null 2>&1; then
    fail "an agent sent to $bad was reported ready"
  fi
done
helm upgrade tidemark-agent deploy/helm/tidemark-agent --namespace "$ns" --reuse-values \
  --set serverUrl="http://tidemark.$ns.svc:7801" --wait --timeout 2m >/dev/null ||
  fail "the agent did not become ready again with the right URL"
echo "PASS: the agent is ready only once the server accepts its heartbeat"

# The charts' NetworkPolicies, which kind's network plugin enforces. The
# checks above show what they allow still works: the agent reached the API
# server and the intake. Here a container joining each pod's network tries a
# web server on port 80 in another namespace, which neither allows.
kubectl create namespace np-target
kubectl -n np-target create deployment web --image=registry.k8s.io/e2e-test-images/agnhost:2.53 \
  -- /agnhost netexec --http-port=80
kubectl -n np-target expose deployment web --port=80
kubectl -n np-target rollout status deployment/web --timeout=2m || fail "the probe target did not start"
probe_spec=$(mktemp)
printf '%s' '{"securityContext":{"runAsUser":65532,"runAsNonRoot":true,"allowPrivilegeEscalation":false,"capabilities":{"drop":["ALL"]},"seccompProfile":{"type":"RuntimeDefault"}}}' >"$probe_spec"
# Prints what a debug container named $2 in pod $1 printed for the shell command $3.
probe() {
  kubectl -n "$ns" debug "$1" --image=registry.k8s.io/e2e-test-images/agnhost:2.53 \
    --container="$2" --custom="$probe_spec" -- sh -c "$3" >/dev/null
  for _ in $(seq 60); do
    [[ -n $(kubectl -n "$ns" get pod "$1" -o jsonpath="{.status.ephemeralContainerStatuses[?(@.name==\"$2\")].state.terminated.exitCode}") ]] && break
    sleep 1
  done
  kubectl -n "$ns" logs "$1" -c "$2"
}
# Reachable from a pod with no policy, so a blocked answer below is the policy's.
open_check='/agnhost connect web.np-target.svc:80 --timeout=3s >/dev/null 2>&1 && echo open || echo blocked'
kubectl -n np-target run np-control --restart=Never --image=registry.k8s.io/e2e-test-images/agnhost:2.53 \
  --command -- sh -c "$open_check"
kubectl -n np-target wait --for=jsonpath='{.status.phase}'=Succeeded pod/np-control --timeout=60s >/dev/null
[[ $(kubectl -n np-target logs np-control) == open ]] || fail "the probe target isn't reachable without a policy"
agent_pod=$(kubectl -n "$ns" get pod -l app.kubernetes.io/name=tidemark-agent -o jsonpath='{.items[0].metadata.name}')
for pod in tidemark-0 "$agent_pod"; do
  got=$(probe "$pod" np-probe "$open_check")
  [[ $got == blocked ]] || fail "$pod could reach port 80 in another namespace: $got"
done
echo "PASS: the NetworkPolicies keep the server and agent from other ports"
