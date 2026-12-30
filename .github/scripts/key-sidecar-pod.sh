#!/usr/bin/env bash
# The key sidecar beside a plain curl container, in a namespace set up as the blueprints' README says. It puts USER's
# key on a request that carries another, sends /health to the gateway's /readyz, answers /m/MODEL/v1/models with MODEL
# alone, leaves malformed /m paths to the gateway, and sends a rotated key without a restart. The curl container holds
# no key and can open no Unix socket of Envoy's, and network-policy.yaml lets the namespace's own pods reach its pods,
# and no other namespace's.
set -euo pipefail

user=${1:?usage: key-sidecar-pod.sh USER}
repo=$(cd "$(dirname "$0")/../.." && pwd)
curl_image=$(grep -om1 'docker.io/curlimages/curl:[^ ]*' "$repo/.github/pins/Dockerfile")
busybox=$(grep -om1 'docker.io/library/busybox:[^ ]*' "$repo/.github/pins/Dockerfile")
ns=l8s-key-sidecar
outside=l8s-key-sidecar-outside
dir=$(mktemp -d)

kubectl apply -f "$repo/deploy/blueprints/restricted-defaults.yaml"
l8s connect "$ns" --user "$user"
kubectl label namespace "$ns" l8s.lemonade-server.ai/blueprint=true
kubectl -n "$ns" apply -f "$repo/deploy/blueprints/network-policy.yaml"
cat > "$dir/kustomization.yaml" <<EOF
resources: [pods.yaml]
components: [$(realpath --relative-to "$dir" "$repo/deploy/blueprints/key-sidecar")]
EOF
cat > "$dir/pods.yaml" <<EOF
apiVersion: apps/v1
kind: Deployment
metadata: {name: client, labels: {l8s.lemonade-server.ai/key-sidecar: "true"}}
spec:
  selector: {matchLabels: {app: client}}
  template:
    metadata: {labels: {app: client}}
    spec:
      containers:
        - {name: client, image: "$curl_image", command: [sleep, infinity]}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: server}
spec:
  selector: {matchLabels: {app: server}}
  template:
    metadata: {labels: {app: server}}
    spec:
      containers:
        - {name: server, image: "$busybox", command: [httpd, -f, -p, "8080"]}
EOF
# kustomize takes a component by relative path only. Deployments, so a pod refused before the admission policy
# takes effect is made again.
kubectl kustomize --load-restrictor LoadRestrictionsNone "$dir" | kubectl -n "$ns" apply -f -
kubectl -n "$ns" rollout status deploy/client --timeout 5m
kubectl -n "$ns" rollout status deploy/server --timeout 5m

# Each path as written, with no normalization of . or .. segments; prints the body, then the status on a line of its own.
get() { kubectl -n "$ns" exec deploy/client -c client -- curl -s --path-as-is -m 30 -w '\n%{http_code}' "$@"; }
status() { tail -n 1 <<< "$1"; }
body() { sed '$d' <<< "$1"; }

models=$(get -H 'Authorization: Bearer l8s-key-sidecar' http://127.0.0.1:13309/v1/models)
[ "$(status "$models")" = 200 ] || { echo "the sidecar's /v1/models, with a placeholder key: $models"; exit 1; }
model=$(body "$models" | jq -er '.data[0].id')
health=$(get http://127.0.0.1:13309/health)
[ "$(status "$health")" = 200 ] || { echo "the sidecar's /health: $health"; exit 1; }
one=$(get "http://127.0.0.1:13309/m/$model/v1/models")
if [ "$(status "$one")" != 200 ] || ! body "$one" | jq -e --arg m "$model" '[.data[].id] == [$m]' >/dev/null; then
  echo "/m/$model/v1/models: $one"
  exit 1
fi
for path in /m/../v1/models /m/./v1/models /m/..%2Fv1/models /m/a%2Fb/v1/models /m/%2e%2e/v1/models; do
  answer=$(get "http://127.0.0.1:13309$path")
  if [ "$(status "$answer")" != 404 ] || grep -q owned_by <<< "$answer"; then
    echo "$path: $answer"
    exit 1
  fi
done
echo "the sidecar puts $user's key on each request, answers /health, lists $model alone at /m/$model/v1/models, and leaves 5 malformed paths to the gateway"

key=$(kubectl -n "$ns" get secret l8s-key -o go-template='{{.data.key | base64decode}}')
kubectl -n "$ns" exec deploy/client -c client -- test ! -e /etc/l8s-key || { echo "the curl container mounts /etc/l8s-key"; exit 1; }
if grep -qF -- "$key" < <(kubectl -n "$ns" exec deploy/client -c client -- cat /proc/1/environ | tr '\0' '\n'); then
  echo "the curl container has the key in its environment"
  exit 1
fi

# Envoy's hot restart listens on abstract Unix sockets, which every container in the pod could open.
sockets=$(kubectl -n "$ns" exec deploy/client -c client -- grep -c envoy_domain_socket /proc/net/unix || true)
[ "$sockets" = 0 ] || { echo "the pod has $sockets of Envoy's hot-restart sockets"; exit 1; }

l8s key rotate --secret "$ns/l8s-key"
start=$SECONDS
# First the gateway refuses the old key, so a 200 from the sidecar after that carries the new one.
until old=$(kubectl -n "$ns" exec -i deploy/client -c client -- curl -s -m 30 -o /dev/null -w '%{http_code}' -H @- \
  --cacert /etc/l8s-ca-bundle/ca.crt https://lemonade.lemonade.svc:13308/v1/models <<< "Authorization: Bearer $key") && [ "$old" = 401 ]; do
  [ $((SECONDS - start)) -lt 60 ] || { echo "the gateway still answers the rotated-out key with $old 60 s after l8s key rotate"; exit 1; }
  sleep 1
done
until [ "$(status "$(get http://127.0.0.1:13309/v1/models)")" = 200 ]; do
  [ $((SECONDS - start)) -lt 300 ] || { echo "the sidecar still sent the old key 300 s after l8s key rotate"; exit 1; }
  sleep 5
done
echo "the sidecar sent the rotated key $((SECONDS - start)) s after l8s key rotate, without a restart"

server=$(kubectl -n "$ns" get pod -l app=server -o jsonpath='{.items[0].status.podIP}')
inside=$(kubectl -n "$ns" exec deploy/client -c client -- curl -s -m 10 -o /dev/null -w '%{http_code}' "http://$server:8080/" || true)
kubectl create namespace "$outside" --dry-run=client -o yaml | kubectl apply -f -
kubectl -n "$outside" run probe --image "$curl_image" --restart Never --overrides '{"spec": {"securityContext": {"runAsNonRoot": true,
  "runAsUser": 1000, "runAsGroup": 1000, "seccompProfile": {"type": "RuntimeDefault"}}, "containers": [{"name": "probe",
  "image": "'"$curl_image"'", "args": ["-s", "-m", "10", "-o", "/dev/null", "-w", "%{http_code}", "http://'"$server"':8080/"],
  "securityContext": {"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}}}]}}'
kubectl -n "$outside" wait --for jsonpath='{.status.phase}'=Failed pod/probe --timeout 2m ||
  kubectl -n "$outside" wait --for jsonpath='{.status.phase}'=Succeeded pod/probe --timeout 10s
from_outside=$(kubectl -n "$outside" logs probe)
echo "the namespace's own pod reaches its server with $inside, and another namespace's with $from_outside, where 000 is no answer"
[ "$inside" != 000 ] && [ "$from_outside" = 000 ]
kubectl delete namespace "$ns" "$outside" --wait=false
