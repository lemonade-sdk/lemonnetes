#!/usr/bin/env bash
# The agents demo that docs/playbooks/agents-with-coder.md describes: Lemonnetes with its gateway, Coder, and
# a workspace whose agent answers through the gateway. Run it from the repository's root; it keeps its
# files, keys and CLIs included, in .demo.
set -euo pipefail

usage() {
  echo "usage: deploy/coder/demo.sh --distribution k3s|rke2|kubeadm|k0s|kind|minikube|k3d|rancher-desktop" \
    "[--workspace DIRECTORY] [--workspace-image IMAGE] [--build | --gateway-image IMAGE [--lemonade-image IMAGE]] [--release NAME] [--namespace NAMESPACE]" >&2
  echo "       deploy/coder/demo.sh --sign-ins [--release NAME] [--namespace NAMESPACE]" >&2
  exit 2
}

distribution=
workspace=deploy/coder/claude-code
workspace_image=
gateway_image=
lemonade_image=
build_from_source=
release=lemonade
namespace=lemonade
named=
sign_ins=
while [ $# -gt 0 ]; do
  case $1 in
    --distribution | --workspace | --workspace-image | --gateway-image | --lemonade-image | --release | --namespace) [ $# -ge 2 ] || usage ;;&
    --distribution) distribution=$2 ;;
    --workspace) workspace=$2 ;;
    --workspace-image) workspace_image=$2 ;;
    --gateway-image) gateway_image=$2 ;;
    --lemonade-image) lemonade_image=$2 ;;
    --release) release=$2 named=yes ;;
    --namespace) namespace=$2 ;;
    --build) build_from_source=yes; shift; continue ;;
    --sign-ins) sign_ins=yes; shift; continue ;;
    *) usage ;;
  esac
  shift 2
done
case $distribution in
  k3s | rke2 | kubeadm | k0s | kind | minikube | k3d | rancher-desktop) [ -z "$sign_ins" ] || usage ;;
  '') [ -n "$sign_ins" ] || usage ;;
  *) usage ;;
esac
[ -z "$build_from_source" ] || [ -z "$gateway_image$lemonade_image" ] || usage
[ -z "$lemonade_image" ] || [ -n "$gateway_image" ] || usage
if [ -z "$sign_ins" ] && { [ ! -f "$workspace/Dockerfile" ] || [ ! -f "$workspace/check.sh" ]; }; then
  echo "$workspace needs a Dockerfile and a check.sh" >&2
  exit 2
fi
# Whether release $2 in namespace $1 is there without the demo's label. Only Helm's "not found" says it isn't; any other
# failure, such as an unreachable cluster, leaves that open, so the script stops.
foreign() {
  local said
  if said=$(helm -n "$1" status "$2" 2>&1 >/dev/null); then
    [ -z "$(helm -n "$1" list --deployed --failed --pending --selector l8s.lemonade-server.ai/demo=true --filter "^$2\$" -q)" ]
    return
  fi
  grep -q 'release: not found' <<< "$said" && return 1
  echo "Helm couldn't tell whether release $2 in namespace $1 is there, so the script stops: $said" >&2
  exit 2
}
if [ -z "$named" ] && [ -z "$sign_ins" ] && foreign "$namespace" "$release"; then
  echo "Release $release in namespace $namespace isn't the demo's, so the script leaves it alone: pass --release $release" \
    "to add the demo's gateway and engine to it, or another --release and --namespace to install the demo beside it" >&2
  exit 2
fi
# The demo's own Coder carries its label; a Secret's name, which another Coder may share, proves nothing.
if [ -z "$sign_ins" ] && foreign coder coder; then
  echo "Release coder in namespace coder isn't the demo's, so the script leaves it alone: the demo installs its own Coder" \
    "there, with its own values and database. Run the demo on another cluster, or remove that Coder first. If an earlier" \
    "run of the demo installed it, helm -n coder uninstall coder removes it and keeps its database, and the demo installs" \
    "it again" >&2
  exit 2
fi

# Git Bash on Windows would otherwise rewrite paths meant for the workspace, such as /etc/l8s.
export MSYS_NO_PATHCONV=1
export CODER_CONFIG_DIR=$PWD/.demo/coder-config
# Coder's CLI keeps its session in the OS keyring on macOS and Windows; keep it in .demo everywhere.
export CODER_USE_KEYRING=false
# K0S runs k0s where it isn't on the host's PATH, such as in a container: docker exec -i k0s k0s
read -ra k0s <<< "${K0S:-sudo k0s}"
coder=.demo/bin/coder
coder_binary="coder-linux-amd64"
if [ "$OSTYPE" = msys ] || [ "$OSTYPE" = cygwin ]; then
  coder=$coder.exe
  coder_binary="coder-windows-amd64.exe"
fi

# Builds $1:dev from the folder $2, and loads it into the cluster as $tagged, tagged with its ID, since a node
# keeps whatever image it already has for a tag.
build() {
  builder=(docker)
  [ "$distribution" != rancher-desktop ] || builder=(nerdctl --namespace k8s.io)
  "${builder[@]}" build --iidfile .demo/image-id -t "$1:dev" "$2"
  id=$(cut -d: -f2 .demo/image-id)
  tagged=$1:${id:0:12}
  "${builder[@]}" tag "$1:dev" "$tagged"
  case $distribution in
    # nerdctl built it in the namespace Rancher Desktop's Kubernetes runs images from.
    rancher-desktop) return ;;
    k3s)
      # K3s's own import, unlike ctr's, lets its embedded registry serve the image to other hosts by digest.
      # One file for each image's name, so a new build's replaces the last one's.
      sudo k3s ctr -n k8s.io images rm "docker.io/library/$tagged" > /dev/null 2>&1 || true
      docker save "$tagged" | sudo install -D -m 600 /dev/stdin "/var/lib/rancher/k3s/agent/images/${1//\//_}.tar"
      waited=0
      until sudo k3s ctr -n k8s.io images ls -q | grep -xF "docker.io/library/$tagged" > /dev/null; do
        [ "$((waited += 1))" -le 60 ] ||
          { echo "K3s didn't import $tagged from its images folder within 60 s; its log says why" >&2; exit 1; }
        sleep 1
      done
      ;;
    rke2) docker save "$tagged" | sudo /var/lib/rancher/rke2/bin/ctr --address /run/k3s/containerd/containerd.sock -n k8s.io images import - ;;
    kubeadm) docker save "$tagged" | sudo ctr -n k8s.io images import - ;;
    k0s) docker save "$tagged" | "${k0s[@]}" ctr images import - ;;
    kind) kind load docker-image "$tagged" ;;
    minikube) minikube image load "$tagged" ;;
    k3d) bash .github/scripts/load-image.sh k3d --image "$tagged" ;;
  esac
  docker image rm "$tagged" > /dev/null
}

# A new port-forward on each call, on a port kubectl picks and holds, so no other program answers there in Coder's place.
# Not localhost, whose IPv6 address another program could hold on the same port. The log is made here, not by the
# background job, which may not have opened it yet when the loop below first reads it.
forward_coder() {
  : > .demo/port-forward.log
  nohup kubectl -n coder port-forward --address 127.0.0.1 svc/coder :80 >> .demo/port-forward.log 2>&1 &
  echo $! >> .demo/port-forward.pid
  port=
  for _ in $(seq 60); do
    port=$(sed -n 's/^Forwarding from 127\.0\.0\.1:\([0-9]*\) .*/\1/p' .demo/port-forward.log)
    [ -n "$port" ] && break
    sleep 1
  done
  [ -n "$port" ] || { echo "kubectl didn't forward Coder to a port; .demo/port-forward.log says why" >&2; exit 1; }
  url=http://127.0.0.1:$port
  # Not curl -o /dev/null, which Git Bash passes to a Windows curl that can't open it.
  curl -sSf --retry 60 --retry-delay 1 --retry-all-errors "$url/healthz" > /dev/null ||
    { echo "Coder didn't answer at $url; .demo/port-forward.log says why" >&2; exit 1; }
}

# After each forward, since the CLI would send its saved session to the last forward's port.
log_in() {
  token=$(printf '{"email": "alice@example.com", "password": "%s"}' "$(cat .demo/coder-password)" |
    curl -sf -H 'Content-Type: application/json' -d @- "$url/api/v2/users/login" | jq -b -r .session_token) ||
    { echo "Coder refused alice's password in .demo/coder-password" >&2; exit 1; }
  # On stdin, the token stays out of the process list; with stdout elsewhere, login opens no browser.
  printf '%s\n' "$token" | "$coder" login "$url" >/dev/null
}

print_sign_ins() {
  cat <<EOF
Coder: $url, through a port-forward in the background. Sign in as alice@example.com, with the password in
  .demo/coder-password, and open alice's workspace, demo. From this terminal:
  CODER_CONFIG_DIR=.demo/coder-config CODER_USE_KEYRING=false $coder ssh -t demo -- claude
The gateway: $gateway_url in the cluster, with its CA in .demo/l8s-ca.pem.
  alice's key for demo is in the Secret l8s-key-$alice_id in the agents namespace.
EOF
  if kubectl -n open-webui get service open-webui >/dev/null 2>&1; then
    echo "Open WebUI: http://localhost:8080, after kubectl -n open-webui port-forward svc/open-webui 8080:80."
    echo "  Sign in with the first account made there. Its key is in the Secret l8s-key in the open-webui namespace."
  fi
  if kubectl -n monitoring get service perses >/dev/null 2>&1; then
    echo "Perses: http://localhost:8081, after kubectl -n monitoring port-forward svc/perses 8081:8080, with no sign-in."
  fi
  echo "To print these again: deploy/coder/demo.sh --sign-ins --release $release --namespace $namespace"
}

# Sets issuer, the namespace that issued the key in agents' Secret $1, old, the key's ID, and session, that ID if its
# Session there is live: one that expired or is being deleted may linger, with its key refused already.
live_key() {
  local secret
  secret=$(kubectl -n agents get secret "$1" --ignore-not-found -o json) || exit 2
  issuer=$(jq -b -r '.metadata.annotations["l8s.lemonade-server.ai/namespace"] // ""' <<< "$secret") || exit 2
  session=
  if [ -n "$issuer" ]; then
    old=$(jq -b -r .data.key <<< "$secret" | base64 -d | sha256sum | cut -d' ' -f1) || exit 2
    session=$(kubectl -n "$issuer" get sessions.l8s.lemonade-server.ai "$old" --ignore-not-found -o json |
      jq -b -r 'select(.metadata.deletionTimestamp == null and (.spec.expirationTime | fromdateiso8601) > now) | .metadata.name') || exit 2
  fi
}

if [ -n "$sign_ins" ]; then
  [ -f .demo/coder-password ] && [ -f "$coder" ] ||
    { echo "No demo in .demo here: run this from the folder where demo.sh ran" >&2; exit 2; }
  gateway_url=https://$release.$namespace.svc:$(helm -n "$namespace" get values "$release" --all -o json | jq -b -r .service.port)
  forward_coder
  log_in
  alice_id=$("$coder" users show alice -o json | jq -b -e -r .id)
  print_sign_ins
  exit
fi
(umask 077 && mkdir -p .demo/bin)

# By default, the release's chart, whose gateway and slim Lemonade images it pins, and the l8s the Quickstart's install downloads.
chart=(oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version "$(sed -n 's/^version: //p' deploy/chart/lemonnetes/Chart.yaml | tr -d '\r')")
image=()
l8s=l8s
if [ -n "$build_from_source" ] || [ -n "$gateway_image" ]; then
  chart=(deploy/chart/lemonnetes)
fi
if [ -n "$build_from_source" ]; then
  echo "== Building the gateway's and the slim Lemonade images and the l8s CLI from this clone"
  build l8s-gateway crates
  gateway_image=$tagged
  build l8s-lemonade deploy/lemonade
  lemonade_image=$tagged
  if [ "$distribution" = rancher-desktop ]; then
    nerdctl build --target cli --platform windows/amd64 --output type=local,dest=.demo/bin crates
  else
    docker build --target cli --output type=local,dest=.demo/bin crates
  fi
  l8s=.demo/bin/l8s
elif [ -z "$gateway_image" ] && ! command -v l8s >/dev/null; then
  [ -x ./l8s ] || [ -x ./l8s.exe ] ||
    { echo "Download the l8s CLI into this folder or onto PATH, as the Quickstart's install does, or pass --build to build it" >&2; exit 2; }
  l8s=./l8s
fi
[ -z "$gateway_image" ] || image=(--set gateway.image="$gateway_image")
# A chart from the clone pins no slimImage, and --reset-then-reuse-values keeps only the values given, so without
# --lemonade-image it runs the one the existing release runs, as a released chart's default.
if [ "${chart[0]}" = deploy/chart/lemonnetes ] && [ -z "$lemonade_image" ]; then
  current=$(helm -n "$namespace" get values "$release" --all -o json 2>/dev/null || echo '{}')
  if [ "$(jq -b -r '.slim' <<< "$current")" != false ]; then
    lemonade_image=$(jq -b -r '.slimImage // ""' <<< "$current")
    [ -n "$lemonade_image" ] ||
      { echo "Pass --lemonade-image with an image built from deploy/lemonade: a chart from this clone pins none" >&2; exit 2; }
  fi
fi
[ -z "$lemonade_image" ] || image+=(--set slimImage="$lemonade_image")
# An image already in the cluster, such as one CI built where no Docker builds Linux images, takes the build's place.
if [ -z "$workspace_image" ]; then
  echo "== Building the workspace's image and loading it into the cluster"
  build "l8s-$(basename "$workspace")" "$workspace"
  workspace_image=$tagged
fi

echo "== Lemonnetes with its gateway, and an engine for agents"
helm show crds "${chart[@]}" | kubectl apply --server-side --force-conflicts --field-manager=helm -f -
first=()
if ! helm -n "$namespace" status "$release" >/dev/null 2>&1; then
  kubectl create namespace "$namespace" --dry-run=client -o yaml | kubectl apply -f -
  kubectl label namespace "$namespace" pod-security.kubernetes.io/enforce=restricted --overwrite
  first=(--labels l8s.lemonade-server.ai/demo=true --set devices=null --set backend=cpu --set service.type=ClusterIP)
fi
selector=app.kubernetes.io/instance=$release,app.kubernetes.io/component=lemonade
# Several hosts: the release's node stays the server's, and the agents' engine runs on every host its labels trust.
place=()
server=
installed=$(helm -n "$namespace" get values "$release" --all -o json 2>/dev/null || echo '{}')
if [ -n "$(jq -b -r '.hostKinds // {} | keys[]' <<< "$installed")" ]; then
  server=$(jq -b -r '.node' <<< "$installed")
else
  node=$(kubectl -n "$namespace" get pod -l "$selector" -o jsonpath='{.items[0].spec.nodeName}' 2>/dev/null || true)
  [ -n "$node" ] || node=$(kubectl get nodes -o jsonpath='{.items[0].metadata.name}')
  place=(--set node="$node")
fi
helm upgrade --install "$release" "${chart[@]}" --namespace "$namespace" --timeout 30m --reset-then-reuse-values "${first[@]}" \
  -f deploy/coder/demo.yaml --set gateway.enabled=true "${image[@]}" "${place[@]}"
for lemonade in $(kubectl -n "$namespace" get deploy -l "$selector" -o name); do
  kubectl -n "$namespace" rollout status "$lemonade" --timeout=15m
done
kubectl -n "$namespace" rollout status "deploy/$release-gateway" --timeout=5m
kubectl -n "$namespace" wait --for=condition=Ready modeldeployments --all --timeout=5m
values=$(helm -n "$namespace" get values "$release" --all -o json)
engine=$(jq -b -c '.engines[0]' <<< "$values")
gateway_url=https://$release.$namespace.svc:$(jq -b -r .service.port <<< "$values")

echo "== PostgreSQL, the agents namespace, and Coder"
kubectl create namespace coder --dry-run=client -o yaml | kubectl apply -f -
kubectl label namespace coder pod-security.kubernetes.io/enforce=restricted l8s.lemonade-server.ai/on-server=true --overwrite
# agents.yaml labels agents too, but after the check below, whose restarts need the label already.
agents=$(kubectl get namespace agents --ignore-not-found -o name) || exit 2
[ -z "$agents" ] || kubectl label namespace agents l8s.lemonade-server.ai/on-server=true --overwrite
# A host that ran a pod in coder or agents could read alice's key, or Coder's token, which starts pods that read it.
off=
if [ -n "$server" ]; then
  off=$(for ns in coder agents; do
    kubectl -n "$ns" get pods -o jsonpath='{range .items[*]}{.metadata.namespace} {.metadata.name} {.spec.nodeName}{"\n"}{end}' || exit 2
  done | awk -v server="$server" 'NF == 3 && $3 != server') || exit 2
fi
# The mark stays until the keys are replaced, so a run after the pods moved, or after this one failed, still stops.
[ -z "$off" ] || [ -z "$agents" ] || kubectl label namespace agents l8s.lemonade-server.ai/keys-exposed=true --overwrite >/dev/null
exposed=
[ -z "$agents" ] ||
  exposed=$(kubectl get namespace agents -o jsonpath='{.metadata.labels.l8s\.lemonade-server\.ai/keys-exposed}') || exit 2
if [ -n "$off" ] || [ -n "$exposed" ]; then
  {
    if [ -n "$off" ]; then
      echo "Pods run off the K3s server, $server, where their hosts could read alice's key or Coder's token:"
      awk '{print "  " $1 "/" $2 " on " $3}' <<< "$off"
    else
      echo "An earlier run found pods off the K3s server, so their hosts could read the keys in agents."
    fi
    keys=$(kubectl -n agents get secret -o name | sed -n 's|^secret/\(l8s-key-.*\)|\1|p') || exit 2
    echo "Run these, which move any pods above, replace the keys once the pods are gone, restart the workspaces with" \
      "the new keys, and clear the mark, then run the demo again:"
    for ns in coder agents; do
      pods=$(awk -v ns="$ns" '$1 == ns {printf " pod/%s", $2}' <<< "$off")
      [ -z "$pods" ] || echo "  kubectl -n $ns rollout restart deployment && kubectl -n $ns wait --for=delete$pods --timeout=5m"
    done
    for key in $keys; do
      live_key "$key"
      [ -z "$session" ] ||
        echo "  $l8s -n $issuer key rotate --as l8s-demo --as-group l8s:operators --secret agents/$key --expires 7d"
    done
    echo "  kubectl -n agents rollout restart deployment"
    echo "  kubectl label namespace agents l8s.lemonade-server.ai/keys-exposed-"
    [ -z "$off" ] || echo "A pod whose local-path volume is bound to its host stays there until the volume's data moves."
  } >&2
  exit 2
fi
# Coder's chart 2.40.2, its image's version in values.yaml.
coder_chart=oci://ghcr.io/coder/chart/coder@sha256:d93cbbbe80f5a317e53c97d578c2460ae81e30e56ff0a874f67c4b3f51e7ff43
# Secrets reach kubectl on stdin, not in its arguments, which any user on the host can list.
if ! kubectl -n coder get secret coder-db >/dev/null 2>&1; then
  # Windows' openssl ends its line with CRLF, and a CR in the URL keeps Coder from starting.
  openssl rand -hex 16 | tr -d '\r' | jq -R -b '{apiVersion: "v1", kind: "Secret", metadata: {name: "coder-db"},
    stringData: {password: ., url: "postgres://coder:\(.)@postgres:5432/coder?sslmode=disable"}}' | kubectl -n coder create -f -
fi
kubectl apply -f deploy/coder/postgres.yaml
# kind's and minikube's nodes cover sysfs files, so runc can't mount sysfs in a workspace's user namespace
# until the node has a whole sysfs mounted elsewhere (kubernetes-sigs/kind issue 3436).
whole_sysfs='mountpoint -q /mnt/sysfs || { mkdir -p /mnt/sysfs && mount -t sysfs -o ro,nosuid,nodev,noexec sysfs /mnt/sysfs; }'
case $distribution in
  kind) for node in $(kind get nodes); do docker exec "$node" sh -c "$whole_sysfs"; done ;;
  minikube) for node in $(minikube node list | cut -f1); do minikube ssh -n "$node" -- "sudo sh -c '$whole_sysfs'"; done ;;
esac
kubectl create --dry-run=client -o json -f deploy/coder/agents.yaml |
  jq -b --arg namespace "$namespace" --arg release "$release" '(.spec.egress[]?.to[] |
    select(.podSelector.matchLabels["app.kubernetes.io/component"] == "gateway")) |=
    (.namespaceSelector.matchLabels["kubernetes.io/metadata.name"] = $namespace | .podSelector.matchLabels["app.kubernetes.io/instance"] = $release) |
    if .metadata.name == "agents-hosts-gateway" then .spec.paramRef |= (.name = $release | .namespace = $namespace) else . end' |
  kubectl apply -f -
# Coder's DERP client looks up its access URL's IPv6 address alone, which cluster DNS's empty answer sends on to the
# host's search domains, so its pod finds the name in /etc/hosts, from a Service made before the pod.
if ! kubectl -n coder get service coder >/dev/null 2>&1; then
  helm upgrade --install coder "$coder_chart" --namespace coder -f deploy/coder/values.yaml --set coder.replicaCount=0 \
    --labels l8s.lemonade-server.ai/demo=true
fi
coder_ip=$(kubectl -n coder get service coder -o jsonpath='{.spec.clusterIP}')
helm upgrade --install coder "$coder_chart" --namespace coder -f deploy/coder/values.yaml --labels l8s.lemonade-server.ai/demo=true \
  --set-json "coder.hostAliases=[{\"ip\": \"$coder_ip\", \"hostnames\": [\"coder.coder.svc\"]}]"
kubectl -n coder rollout status deploy/postgres --timeout=5m
kubectl -n coder rollout status deploy/coder --timeout=5m

echo "== The gateway's certificate for workspaces, and a Lemonnetes User for alice"
tls=$(kubectl -n "$namespace" get deploy "$release-gateway" -o jsonpath='{.spec.template.spec.volumes[?(@.name=="tls")].secret.secretName}')
kubectl -n "$namespace" get secret "$tls" -o jsonpath='{.data.ca\.crt}' | base64 -d > .demo/l8s-ca.pem
kubectl -n agents create configmap l8s-ca --from-file=ca.crt=.demo/l8s-ca.pem --dry-run=client -o yaml | kubectl apply -f -
kubectl -n "$namespace" get users.l8s.lemonade-server.ai alice >/dev/null 2>&1 || "$l8s" -n "$namespace" user add alice

echo "== Coder's first user, alice, alice's key, and the template"
forward_coder
# Coder's CLI for this computer, which on Windows reaches K3s in WSL2 or Rancher Desktop's Kubernetes alike.
kubectl get --raw "/api/v1/namespaces/coder/services/coder:80/proxy/bin/$coder_binary" > "$coder"
chmod +x "$coder"
[ -f .demo/coder-password ] || (umask 077 && openssl rand -hex 16 | tr -d '\r' > .demo/coder-password)
if curl -sf "$url/api/v2/users/first" > /dev/null; then
  log_in
else
  CODER_FIRST_USER_PASSWORD=$(cat .demo/coder-password) "$coder" login "$url" --first-user-username alice \
    --first-user-email alice@example.com --first-user-full-name Alice --first-user-trial=false
fi
alice_id=$("$coder" users show alice -o json | jq -b -e -r .id)
# A key works only at the gateway in the namespace that issued it, so a run for another namespace issues another,
# as does a run after the key closed or expired, or one whose key an earlier demo issued at the interactive class.
live_key "l8s-key-$alice_id"
if [ -n "$session" ] && [ "$issuer" = "$namespace" ]; then
  spec=$(kubectl -n "$issuer" get sessions.l8s.lemonade-server.ai "$old" --ignore-not-found -o json) || exit 2
  # A Session gone since live_key read it is no live key; otherwise, only a key as an earlier demo issued it: alice's,
  # with no tags, at the default interactive class.
  if [ -z "$spec" ]; then
    session=
  elif jq -b -e '(.spec.class // "interactive") == "interactive" and (.spec.label // []) == [] and
    any(.metadata.ownerReferences[]?; .kind == "User" and .name == "alice")' <<< "$spec" > /dev/null; then
    "$l8s" -n "$issuer" key close --as l8s-demo --as-group l8s:operators "$old"
    session=
  fi
fi
if [ "$issuer" != "$namespace" ] && [ -n "$session" ]; then
  "$l8s" -n "$issuer" key close --as l8s-demo --as-group l8s:operators "$old"
fi
if [ "$issuer" != "$namespace" ] || [ -z "$session" ]; then
  "$l8s" -n "$namespace" key create --as l8s-demo --as-group l8s:operators --user alice --class agent --expires 7d --secret "agents/l8s-key-$alice_id"
fi
# Coder's terraform init downloads the providers from GitHub and doesn't retry a download; a push that fails changes nothing.
for attempt in 1 2 3; do
  "$coder" templates push claude-code -d deploy/coder/template --variable image="$workspace_image" \
    --variable model="$(jq -b -r .model <<< "$engine")" --variable context_tokens="$(jq -b -r .ctxSize <<< "$engine")" \
    --variable max_output_tokens="$(jq -b -r '[.ctxSize / 8, 8192] | min | floor' <<< "$engine")" --variable gateway="$gateway_url" --yes && break
  [ "$attempt" -lt 3 ] || { echo "Coder didn't take the template in 3 pushes; their output, above, says why" >&2; exit 1; }
  echo "== The template's push $attempt of 3 failed; pushing again in 15 s"
  sleep 15
done

echo "== alice's workspace, demo"
# Each build's terraform init downloads the providers, as the template's push does. A create that fails at its dry run
# makes no workspace, and one that fails at its build leaves a failed build. Update moves a workspace to the pushed
# template, which start alone wouldn't, and start runs a failed or stopped one again, which update skips as up to date.
for attempt in 1 2 3; do
  if ! "$coder" show demo >/dev/null 2>&1; then
    "$coder" create --template claude-code demo --yes --use-parameter-defaults && break
  else
    "$coder" update demo --yes --use-parameter-defaults && "$coder" start demo --yes && break
  fi
  [ "$attempt" -lt 3 ] || { echo "Coder didn't build demo in 3 tries; their output, above, says why" >&2; exit 1; }
  echo "== demo's build $attempt of 3 failed; trying again in 15 s"
  sleep 15
done

echo "== Waiting up to 5 minutes for demo's agent to connect to Coder"
agent=
for _ in $(seq 60); do
  agent=$("$coder" list -o json | jq -b -r '.[] | select(.name == "demo") | .latest_build.resources[].agents[]?.status')
  [ "$agent" = connected ] && break
  sleep 5
done
if [ "$agent" != connected ]; then
  id=$("$coder" list -o json | jq -b -r '.[] | select(.name == "demo") | .id')
  kubectl -n agents describe pod -l "app.kubernetes.io/instance=coder-$id" >&2
  echo "demo's agent didn't connect to Coder in 5 minutes, and Coder says it's ${agent:-missing}; its pod, above, says why" >&2
  exit 1
fi

echo "== demo's agents' answers through the gateway, and what the workspace reaches"
"$coder" ssh demo -- sh -s < "$workspace/check.sh"
echo "== The template's managed settings and the image's shell startup files in demo, each read-only"
"$coder" ssh demo -- sh -s "$gateway_url" <<'EOF'
set -eu
refused() {
  if "$@" 2>/dev/null; then
    echo "demo: $* wasn't refused" >&2
    exit 1
  fi
}
settings=/etc/claude-code/managed-settings.d
grep -qF "\"$1\"" "$settings/gateway.json" || { echo "demo: gateway.json doesn't pin $1" >&2; exit 1; }
grep -qF "\"$1/mcp\"" /etc/claude-code/managed-mcp.json || { echo "demo: managed-mcp.json lacks $1/mcp" >&2; exit 1; }
[ -f "$settings/ask.json" ] || [ -f "$settings/agentic.json" ] || { echo "demo: no mode's rules in $settings" >&2; exit 1; }
grep -qF "base_url = \"$1/v1\"" /etc/codex/requirements.toml || { echo "demo: Codex's requirements.toml doesn't pin $1/v1" >&2; exit 1; }
grep -qF "url = \"$1/mcp\"" /etc/codex/requirements.toml || { echo "demo: Codex's requirements.toml doesn't allow $1/mcp" >&2; exit 1; }
refused touch "$settings/added.json"
refused touch /etc/claude-code/managed-mcp.json
refused touch /etc/codex/requirements.toml
for file in .bash_profile .profile .bashrc .bash_logout; do
  cmp -s ~/"$file" "/etc/skel/$file" || { echo "demo: ~/$file isn't the image's" >&2; exit 1; }
  refused mv ~/"$file" ~/"$file.moved"
  refused sh -c "echo >> ~/$file"
done
# The host's own user namespace maps every ID to itself.
awk '$1 == 0 && $2 == 0 && $3 == 4294967295 {host = 1} END {exit host || !NR}' /proc/self/uid_map ||
  { echo "demo: runs in the host's user namespace: $(cat /proc/self/uid_map)" >&2; exit 1; }
EOF
gateway=$("$coder" ssh demo -- "curl -s -m 5 --cacert /etc/l8s/ca.crt -o /dev/null -w '%{http_code}' $gateway_url/readyz || true")
internet=$("$coder" ssh demo -- "curl -s -m 5 -o /dev/null -w '%{http_code}' https://github.com || true")
direct=
for lemonade in $(kubectl -n "$namespace" get pod -l "$selector" -o jsonpath='{.items[*].status.podIP}'); do
  direct="${direct:+$direct }$("$coder" ssh demo -- "curl -s -m 5 -o /dev/null -w '%{http_code}' http://$lemonade:13305/live || true")"
done
echo "From the workspace, the gateway answers $gateway, the internet $internet, and Lemonade's pods $direct, where 000 is no answer."
[ "$gateway" = 200 ] && [ "$internet" = 000 ] && [ -n "$direct" ] && [ -z "$(tr -d ' ' <<< "${direct//000/}")" ] || exit 1
lookup=$("$coder" ssh demo -- "getent hosts github.com || true")
# Past the workspace's resolv.conf, straight to a cluster DNS pod: a query for github.com, whose answer starts with its ID, 12 34.
dns=$(kubectl -n kube-system get pod -l k8s-app=kube-dns -o jsonpath='{.items[0].status.podIP}')
probe=$(cat <<'EOF'
set -e
exec 3<>"/dev/udp/$1/53"
printf '\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x06github\x03com\x00\x00\x01\x00\x01' >&3
echo sent
timeout 5 head -c 2 <&3 | od -An -tx1 || true
EOF
)
answer=$("$coder" ssh demo -- bash -s "$dns" <<< "$probe" | tr -d '\r')
reply=$(grep -vx sent <<< "$answer" | tr -d '\n' || true)
echo "From the workspace, github.com resolves to ${lookup:-nothing}, and cluster DNS answers ${reply:-nothing}."
grep -qx sent <<< "$answer" && [ -z "$lookup" ] && [ -z "$(tr -d ' ' <<< "$reply")" ] || exit 1
if [ -n "$server" ]; then
  id=$("$coder" list -o json | jq -b -r '.[] | select(.name == "demo") | .id')
  placed=$(kubectl -n agents get pod -l "app.kubernetes.io/instance=coder-$id" -o jsonpath='{.items[*].spec.nodeName}')
  echo "demo's workspace runs on $placed, and the K3s server is $server."
  [ "$placed" = "$server" ] || exit 1
fi

echo
echo "The demo runs."
print_sign_ins
