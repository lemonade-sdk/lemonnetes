#!/usr/bin/env bash
# Install the chart through Argo CD's core install, from a git daemon in the cluster, then sync again with no
# change, then with an engine's context changed, with prune, as other-distributions.md says. Each sync must end Synced
# and Healthy, with every engine Ready and Lemonade serving, after one download and, on the CPU, no stop; through the
# syncs with no change and with the context changed, Lemonade's pod must stay, and stay ready.
# Then deleting the Application, with its resources, must leave the models' volume and the models on it, and Argo CD
# must take over a Helm install of the chart the same way.
set -euo pipefail

image=${1:?usage: argo-cd.sh GATEWAY_IMAGE LEMONADE_IMAGE}
lemonade=${2:?usage: argo-cd.sh GATEWAY_IMAGE LEMONADE_IMAGE}
manifest=https://raw.githubusercontent.com/argoproj/argo-cd/v3.6.6/manifests/core-install.yaml
manifest_sha256=148cc5d3c84c8b6c3b12148f282bbf7e2e80798b6cc2f9d916268ecc01e5be6b
argocd=quay.io/argoproj/argocd:v3.6.6@sha256:f9e5538c04b2939ba54b4b880af4eeefd5cd8a87b4c64c8eb7bafb2e7fa057dc
busybox=$(grep -om1 'docker.io/library/busybox:[^ ]*' "$(dirname "$0")/../pins/Dockerfile")
redis=public.ecr.aws/docker/library/redis:8.10.1-alpine@sha256:ef216d85ec44f4fdf7c0e6df2d1757a4734ed32fbb278cabd3181b5a27353b79
work=$(mktemp -d)

bash "$(dirname "$0")/fetch.sh" "$manifest" "$manifest_sha256" "$work/argo-cd.yaml"
# Redis is the one image the install pulls with imagePullPolicy Always, from public.ecr.aws. Each node pulls it first,
# where a failed or throttled pull shows its error and tries again, and the pod takes it as present.
sed -i -e "s#image: ${argocd%@*}\$#image: $argocd#" -e "s#image: ${redis%@*}\$#image: $redis#" \
  -e "\#image: $redis\$#{n;s#imagePullPolicy: Always\$#imagePullPolicy: IfNotPresent#}" "$work/argo-cd.yaml"
[ "$(grep -c '^ *image: .*@sha256:' "$work/argo-cd.yaml")" = "$(grep -c '^ *image: ' "$work/argo-cd.yaml")" ]
grep -A1 "image: $redis\$" "$work/argo-cd.yaml" | grep -q 'imagePullPolicy: IfNotPresent$'
# When public.ecr.aws fails every try, as it does for whole runs at times, Google's Docker Hub mirror serves the same
# digest, which ctr then names as the manifest does.
mirror=mirror.gcr.io/library/redis@${redis#*@}
for node in $(kind get nodes --name l8s); do
  bash "$(dirname "$0")/retry.sh" docker exec "$node" crictl pull "$redis" > /dev/null || {
    bash "$(dirname "$0")/retry.sh" docker exec "$node" crictl pull "$mirror" > /dev/null
    for name in "${redis%%:*}@${redis#*@}" "${redis%@*}"; do docker exec "$node" ctr -n k8s.io images tag "$mirror" "$name" > /dev/null; done
  }
done
kubectl create namespace argocd
kubectl -n argocd apply --server-side -f "$work/argo-cd.yaml" >/dev/null
# Until the API server sets a CRD's conditions, kubectl wait --for=condition fails on it rather than waiting.
for crd in appprojects.argoproj.io applications.argoproj.io; do
  for _ in $(seq 60); do
    [ "$(kubectl get crd "$crd" -o jsonpath='{.status.conditions[?(@.type=="Established")].status}')" != True ] || break
    sleep 1
  done
  [ "$(kubectl get crd "$crd" -o jsonpath='{.status.conditions[?(@.type=="Established")].status}')" = True ]
done
# The core install has no API server, which would make the default project.
kubectl apply -f - <<'EOF'
apiVersion: argoproj.io/v1alpha1
kind: AppProject
metadata: {name: default, namespace: argocd}
spec:
  sourceRepos: ["*"]
  destinations: [{namespace: "*", server: "*"}]
  clusterResourceWhitelist: [{group: "*", kind: "*"}]
EOF

# The chart's repository: this checkout's chart, one commit, served by git daemon from Argo CD's own image.
kubectl -n argocd create deployment gitd --image="$argocd" -- \
  sh -c 'mkdir -p /tmp/repos && exec git daemon --export-all --base-path=/tmp/repos --reuseaddr'
kubectl -n argocd expose deployment gitd --port 9418
mkdir "$work/src"
cp -r deploy/chart/lemonnetes "$work/src/chart"
git -C "$work/src" init -q -b main
git -C "$work/src" add .
git -C "$work/src" -c user.name=ci -c user.email=ci@example.com commit -qm chart
git clone -q --bare "$work/src" "$work/chart.git"
kubectl -n argocd rollout status deploy/gitd --timeout=5m
kubectl -n argocd cp "$work/chart.git" "$(kubectl -n argocd get pod -l app=gitd -o jsonpath='{.items[0].metadata.name}'):/tmp/repos/chart.git"
for deployment in argocd-repo-server argocd-redis; do kubectl -n argocd rollout status "deploy/$deployment" --timeout=10m; done
kubectl -n argocd rollout status statefulset/argocd-application-controller --timeout=10m

# What other-distributions.md's GitOps section asks for: the CA and keys as Secrets of their own, and the node and API server named.
kubectl create namespace lemonade
kubectl label namespace lemonade pod-security.kubernetes.io/enforce=restricted
helm show crds deploy/chart/lemonnetes | kubectl apply --server-side -f - >/dev/null
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 2 -subj /CN=ca -keyout "$work/ca.key" -out "$work/ca.crt" 2>/dev/null
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj /CN=lemonade -keyout "$work/tls.key" -out "$work/tls.csr" 2>/dev/null
openssl x509 -req -in "$work/tls.csr" -CA "$work/ca.crt" -CAkey "$work/ca.key" -CAcreateserial -days 2 \
  -extfile <(echo 'subjectAltName=DNS:lemonade,DNS:lemonade.lemonade.svc,DNS:localhost') -out "$work/tls.crt" 2>/dev/null
kubectl -n lemonade create secret generic lemonade-tls --type=kubernetes.io/tls \
  --from-file=tls.crt="$work/tls.crt" --from-file=tls.key="$work/tls.key" --from-file=ca.crt="$work/ca.crt" >/dev/null
kubectl -n lemonade create secret generic lemonade-keys \
  --from-literal=api-key="$(openssl rand -hex 24)" --from-literal=admin-api-key="$(openssl rand -hex 24)" >/dev/null
api=$(kubectl get endpointslice -n default kubernetes -o json | jq -c '{cidrs: [.endpoints[].addresses[] | "\(.)/32"], ports: [.ports[].port]}')
yq -o=json tests/e2e/models.yaml | jq --arg node "$(kubectl get nodes -o jsonpath='{.items[0].metadata.name}')" --arg image "$image" --arg lemonade "$lemonade" --argjson api "$api" '{
  models, engines: .engines[:1], devices: {}, backend: "cpu", service: {type: "ClusterIP"}, node: $node,
  gateway: {image: $image, apiServer: $api}, slimImage: $lemonade, tools: {enabled: false},
  tls: {source: "existing", existingSecret: "lemonade-tls"}, apiKey: {existingSecret: "lemonade-keys"}}' > "$work/values.json"
app() {
  jq -n --slurpfile values "$work/values.json" '{apiVersion: "argoproj.io/v1alpha1", kind: "Application",
    metadata: {name: "lemonade", namespace: "argocd", finalizers: ["resources-finalizer.argocd.argoproj.io"]},
    spec: {project: "default",
      source: {repoURL: "git://gitd.argocd.svc.cluster.local/chart.git", targetRevision: "main", path: "chart",
        helm: {releaseName: "lemonade", valuesObject: $values[0]}},
      destination: {server: "https://kubernetes.default.svc", namespace: "lemonade"}}}' | kubectl apply -f -
}

sync() {
  local name=$1 since state pods before watcher=
  echo "== the sync: $name"
  since=$(date -u +%FT%TZ)
  if [ "$name" != install ]; then
    before=$(kubectl -n lemonade get pods -l app.kubernetes.io/component=lemonade -o jsonpath='{.items[*].metadata.uid}')
    : > "$work/ready"
    while true; do
      kubectl -n lemonade get deploy lemonade -o jsonpath='{.status.readyReplicas}{"\n"}' >> "$work/ready" || true
      sleep 1
    done &
    watcher=$!
  fi
  kubectl -n argocd patch app lemonade --type merge -p '{"operation": {"sync": {"revision": "main", "prune": true}}}'
  for _ in $(seq 300); do
    state=$(kubectl -n argocd get app lemonade -o json)
    if ! jq -e --arg since "$since" '.status.operationState.startedAt < $since' <<< "$state" >/dev/null &&
      ! jq -e '.status.operationState.phase == "Running"' <<< "$state" >/dev/null; then
      break
    fi
    sleep 3
  done
  jq '.status.operationState | {phase, message}' <<< "$state"
  jq -e '.status.operationState.phase == "Succeeded"' <<< "$state" >/dev/null
  kubectl -n lemonade rollout status deploy/lemonade --timeout=10m
  for _ in $(seq 100); do
    state=$(kubectl -n argocd get app lemonade -o json)
    ! jq -e '.status.sync.status == "Synced" and .status.health.status == "Healthy"' <<< "$state" >/dev/null || break
    sleep 3
  done
  jq -e '.status.sync.status == "Synced" and .status.health.status == "Healthy"' <<< "$state"
  kubectl -n lemonade wait --for=condition=Ready modeldeployments --all --timeout=5m
  pods=$(kubectl -n lemonade get events -o json | jq -r --arg since "$since" '.items[] |
    select((.lastTimestamp // .eventTime) >= $since and .involvedObject.kind == "Job" and .reason == "SuccessfulCreate") | .involvedObject.name')
  echo "Jobs' pods: $(sort <<< "$pods" | uniq -c | paste -sd ' ')"
  [ "$(grep -cx lemonade-download <<< "$pods")" = 1 ]
  [ "$(grep -cx lemonade-stop <<< "$pods")" = 0 ]
  if [ -n "$watcher" ]; then
    kill "$watcher"
    wait "$watcher" || true
    echo "Lemonade ready in $(grep -cx 1 "$work/ready") of $(wc -l < "$work/ready") samples"
    [ -s "$work/ready" ]
    [ "$(grep -cvx 1 "$work/ready")" = 0 ]
    [ "$(kubectl -n lemonade get pods -l app.kubernetes.io/component=lemonade -o jsonpath='{.items[*].metadata.uid}')" = "$before" ]
  fi
  # shellcheck disable=SC2016 # The key expands in Lemonade's container.
  grep -q Qwen3-0.6B < <(kubectl -n lemonade exec deploy/lemonade -c lemonade -- \
    sh -c 'curl -sf -H "Authorization: Bearer $LEMONADE_ADMIN_API_KEY" http://127.0.0.1:13305/api/v1/models')
}

app
sync install
sync "no change"
# The default engine, declared with another context: a new ModelDeployment, whose name carries a hash of its settings,
# which prune puts in place of the old one's.
engine=$(kubectl -n lemonade get modeldeployments -o jsonpath='{.items[0].metadata.labels.l8s\.lemonade-server\.ai/engine}')
[ -n "$engine" ]
jq --arg engine "$engine" '.engines = [{name: $engine, model: .models[0].name, tags: [], ctxSize: 8192}]' "$work/values.json" > "$work/changed.json"
mv "$work/changed.json" "$work/values.json"
app
sync context
[ "$(kubectl -n lemonade get modeldeployments -o name | wc -l)" = 1 ]

echo "== deleting the Application, with its resources"
kubectl -n argocd delete application lemonade --timeout=5m
kubectl -n lemonade wait --for=delete deploy/lemonade --timeout=2m
kubectl -n lemonade get pvc lemonade-models -o json > "$work/pvc.json"
jq -e '.metadata.deletionTimestamp == null' "$work/pvc.json"
kubectl -n lemonade run models-kept --restart=Never --image="$busybox" --overrides="$(jq -n --arg image "$busybox" '{spec: {
  securityContext: {runAsNonRoot: true, runAsUser: 10001, runAsGroup: 10001, seccompProfile: {type: "RuntimeDefault"}},
  containers: [{name: "models-kept", image: $image, command: ["sh", "-c", "test -s /data/l8s/models && find /data -name \"*.gguf\" | grep ."],
    volumeMounts: [{name: "data", mountPath: "/data", readOnly: true}],
    securityContext: {allowPrivilegeEscalation: false, capabilities: {drop: ["ALL"]}}}],
  volumes: [{name: "data", persistentVolumeClaim: {claimName: "lemonade-models"}}]}}')"
for _ in $(seq 60); do
  phase=$(kubectl -n lemonade get pod models-kept -o jsonpath='{.status.phase}')
  [ "$phase" != Succeeded ] && [ "$phase" != Failed ] || break
  sleep 3
done
kubectl -n lemonade logs models-kept
[ "$phase" = Succeeded ]

echo "== Argo CD taking over a Helm install"
# Argo CD leaves its hook Jobs, each with its finalizer, and the kept volume, which a new Helm release can't adopt.
kubectl -n lemonade delete pod models-kept
for job in $(kubectl -n lemonade get jobs -o name); do
  kubectl -n lemonade patch "$job" --type merge -p '{"metadata": {"finalizers": null}}'
done
kubectl -n lemonade delete jobs --all --cascade=foreground --timeout=2m
kubectl -n lemonade delete pvc lemonade-models --timeout=2m
helm install lemonade deploy/chart/lemonnetes --namespace lemonade -f "$work/values.json" --timeout 20m
kubectl -n lemonade rollout status deploy/lemonade --timeout=10m
app
sync takeover
