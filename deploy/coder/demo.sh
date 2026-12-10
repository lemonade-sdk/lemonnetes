#!/usr/bin/env bash
# The agents demo that docs/playbooks/agents-with-coder.md describes: Lemonnetes with its gateway, Coder, and
# a workspace whose agent answers through the gateway. Run it from the repository's root; it keeps its
# files, keys and CLIs included, in .demo.
set -euo pipefail

usage() {
  echo "usage: deploy/coder/demo.sh --distribution k3s|rke2|kubeadm|k0s|kind|minikube|k3d|rancher-desktop" \
    "[--workspace DIRECTORY] [--workspace-image IMAGE] [--build | --gateway-image IMAGE] [--release NAME] [--namespace NAMESPACE] [--host NODE]" >&2
  exit 2
}

distribution=
workspace=deploy/coder/claude-code
workspace_image=
gateway_image=
build_from_source=
release=lemonade
namespace=lemonade
host=
named=
while [ $# -gt 0 ]; do
  case $1 in
    --distribution | --workspace | --workspace-image | --gateway-image | --release | --namespace | --host) [ $# -ge 2 ] || usage ;;&
    --distribution) distribution=$2 ;;
    --workspace) workspace=$2 ;;
    --workspace-image) workspace_image=$2 ;;
    --gateway-image) gateway_image=$2 ;;
    --release) release=$2 named=yes ;;
    --namespace) namespace=$2 ;;
    --host) host=$2 ;;
    --build) build_from_source=yes; shift; continue ;;
    *) usage ;;
  esac
  shift 2
done
case $distribution in
  k3s | rke2 | kubeadm | k0s | kind | minikube | k3d | rancher-desktop) ;;
  *) usage ;;
esac
[ -z "$build_from_source" ] || [ -z "$gateway_image" ] || usage
if [ ! -f "$workspace/Dockerfile" ] || [ ! -f "$workspace/check.sh" ]; then
  echo "$workspace needs a Dockerfile and a check.sh" >&2
  exit 2
fi
if [ -z "$named" ] && helm -n "$namespace" status "$release" >/dev/null 2>&1 &&
  [ -z "$(helm -n "$namespace" list --selector l8s.lemonade-server.ai/demo=true --filter "^$release\$" -q)" ]; then
  echo "Release $release in namespace $namespace isn't the demo's, so the script leaves it alone: pass --release $release" \
    "to add the demo's gateway and engine to it, or another --release and --namespace to install the demo beside it" >&2
  exit 2
fi

# Git Bash on Windows would otherwise rewrite paths meant for the workspace, such as /etc/l8s.
export MSYS_NO_PATHCONV=1
export CODER_CONFIG_DIR=$PWD/.demo/coder-config
# Coder's CLI keeps its session in the OS keyring on macOS and Windows; keep it in .demo everywhere.
export CODER_USE_KEYRING=false
(umask 077 && mkdir -p .demo/bin)
# K0S runs k0s where it isn't on the host's PATH, such as in a container: docker exec -i k0s k0s
read -ra k0s <<< "${K0S:-sudo k0s}"

build() {
  if [ "$distribution" = rancher-desktop ]; then
    nerdctl --namespace k8s.io build -t "$1" "$2"
    return
  fi
  docker build -t "$1" "$2"
  case $distribution in
    k3s)
      # K3s's own import, unlike ctr's, lets its embedded registry serve the image to other hosts by digest.
      sudo k3s ctr -n k8s.io images rm "docker.io/library/$1" > /dev/null 2>&1 || true
      docker save "$1" | sudo install -D -m 600 /dev/stdin "/var/lib/rancher/k3s/agent/images/${1//[:\/]/_}.tar"
      waited=0
      until sudo k3s ctr -n k8s.io images ls -q | grep -xF "docker.io/library/$1" > /dev/null; do
        [ "$((waited += 1))" -le 60 ] ||
          { echo "K3s didn't import $1 from its images folder within 60 s; its log says why" >&2; exit 1; }
        sleep 1
      done
      ;;
    rke2) docker save "$1" | sudo /var/lib/rancher/rke2/bin/ctr --address /run/k3s/containerd/containerd.sock -n k8s.io images import - ;;
    kubeadm) docker save "$1" | sudo ctr -n k8s.io images import - ;;
    k0s) docker save "$1" | "${k0s[@]}" ctr images import - ;;
    kind) kind load docker-image "$1" ;;
    minikube) minikube image load "$1" ;;
    k3d) k3d image import "$1" --cluster "${K3D_CLUSTER:-l8s}" ;;
  esac
}

# By default, the release's chart, whose gateway image it pins, and the l8s the README's Try it downloads.
chart=(oci://ghcr.io/lemonade-sdk/charts/lemonnetes --version "$(sed -n 's/^version: //p' deploy/chart/lemonnetes/Chart.yaml | tr -d '\r')")
image=()
l8s=l8s
built=
if [ -n "$build_from_source" ] || [ -n "$gateway_image" ]; then
  chart=(deploy/chart/lemonnetes)
fi
if [ -n "$build_from_source" ]; then
  echo "== Building the gateway's image and the l8s CLI from this clone"
  built=yes
  gateway_image="l8s-gateway:dev"
  build "$gateway_image" crates
  if [ "$distribution" = rancher-desktop ]; then
    nerdctl build --target cli-windows --output type=local,dest=.demo/bin crates
  else
    docker build --target cli --output type=local,dest=.demo/bin crates
  fi
  l8s=.demo/bin/l8s
elif [ -z "$gateway_image" ] && ! command -v l8s >/dev/null; then
  [ -x ./l8s ] || [ -x ./l8s.exe ] ||
    { echo "Download the l8s CLI into this folder or onto PATH, as the README's Try it does, or pass --build to build it" >&2; exit 2; }
  l8s=./l8s
fi
[ -z "$gateway_image" ] || image=(--set gateway.image="$gateway_image")
# An image already in the cluster, such as one CI built where no Docker builds Linux images, takes the build's place.
if [ -z "$workspace_image" ]; then
  echo "== Building the workspace's image and loading it into the cluster"
  workspace_image="l8s-$(basename "$workspace"):dev"
  build "$workspace_image" "$workspace"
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
hosts=$(helm -n "$namespace" get values "$release" --all -o json 2>/dev/null | jq -b -r '.hosts // [] | .[].node' || true)
if [ -n "$hosts" ]; then
  # Several hosts: the release's node stays as it is, and the agents' engine runs on --host, or the first host.
  [ -n "$host" ] || host=$(head -n 1 <<< "$hosts")
  grep -qxF "$host" <<< "$hosts" || { echo "--host $host isn't one of the release's hosts: $(paste -sd " " <<< "$hosts")" >&2; exit 2; }
  place=(--set "engines[0].host=$host")
else
  [ -z "$host" ] || { echo "--host is for a release with several hosts, and $release has none" >&2; exit 2; }
  node=$(kubectl -n "$namespace" get pod -l "$selector" -o jsonpath='{.items[0].spec.nodeName}' 2>/dev/null || true)
  [ -n "$node" ] || node=$(kubectl get nodes -o jsonpath='{.items[0].metadata.name}')
  place=(--set node="$node")
fi
helm upgrade --install "$release" "${chart[@]}" --namespace "$namespace" --timeout 30m --reset-then-reuse-values "${first[@]}" \
  -f deploy/coder/demo.yaml --set gateway.enabled=true "${image[@]}" "${place[@]}"
if [ -n "$built" ]; then
  # An image built again keeps its tag, so the gateway restarts to run it.
  kubectl -n "$namespace" rollout restart "deploy/$release-gateway"
fi
for lemonade in $(kubectl -n "$namespace" get deploy -l "$selector" -o name); do
  kubectl -n "$namespace" rollout status "$lemonade" --timeout=15m
done
kubectl -n "$namespace" rollout status "deploy/$release-gateway" --timeout=5m
kubectl -n "$namespace" wait --for=condition=Ready modeldeployments --all --timeout=5m
values=$(helm -n "$namespace" get values "$release" --all -o json)
engine=$(jq -b -c '.engines[0]' <<< "$values")
gateway_url=https://$release.$namespace.svc:$(jq -b -r .service.port <<< "$values")

echo "== PostgreSQL, the agents namespace, and Coder"
curl -fsSL -o .demo/coder-chart.tgz https://helm.coder.com/v2/coder_helm_2.40.0.tgz
echo "6980d17e7ca38df57fd0f5e40e10fbb825539a463015ce9a6c722603651821b2  .demo/coder-chart.tgz" | sha256sum -c -
kubectl create namespace coder --dry-run=client -o yaml | kubectl apply -f -
kubectl label namespace coder pod-security.kubernetes.io/enforce=restricted --overwrite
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
    (.namespaceSelector.matchLabels["kubernetes.io/metadata.name"] = $namespace | .podSelector.matchLabels["app.kubernetes.io/instance"] = $release)' |
  kubectl apply -f -
helm upgrade --install coder .demo/coder-chart.tgz --namespace coder -f deploy/coder/values.yaml
kubectl -n coder rollout status deploy/postgres --timeout=5m
kubectl -n coder rollout status deploy/coder --timeout=5m

echo "== The gateway's certificate for workspaces, and a Lemonnetes User for alice"
tls=$(kubectl -n "$namespace" get deploy "$release-gateway" -o jsonpath='{.spec.template.spec.volumes[?(@.name=="tls")].secret.secretName}')
kubectl -n "$namespace" get secret "$tls" -o jsonpath='{.data.ca\.crt}' | base64 -d > .demo/l8s-ca.pem
kubectl -n agents create configmap l8s-ca --from-file=ca.crt=.demo/l8s-ca.pem --dry-run=client -o yaml | kubectl apply -f -
kubectl -n "$namespace" get users.l8s.lemonade-server.ai alice >/dev/null 2>&1 || "$l8s" -n "$namespace" user add alice

echo "== Coder's first user, alice, alice's key, and the template"
# A new port-forward on every run, on a port kubectl picks and holds, so no other program answers there in Coder's place.
# Not localhost, whose IPv6 address another program could hold on the same port. The log is made here, not by the
# background job, which may not have opened it yet when the loop below first reads it.
: > .demo/port-forward.log
nohup kubectl -n coder port-forward --address 127.0.0.1 svc/coder :80 >> .demo/port-forward.log 2>&1 &
echo $! >> .demo/port-forward.pid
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
coder_service=/api/v1/namespaces/coder/services/coder:80/proxy
# Coder's CLI for this computer, which on Windows reaches K3s in WSL2 or Rancher Desktop's Kubernetes alike.
if [ "$OSTYPE" = msys ] || [ "$OSTYPE" = cygwin ]; then
  coder=.demo/bin/coder.exe
  kubectl get --raw "$coder_service/bin/coder-windows-amd64.exe" > "$coder"
else
  coder=.demo/bin/coder
  kubectl get --raw "$coder_service/bin/coder-linux-amd64" > "$coder"
  chmod +x "$coder"
fi
[ -f .demo/coder-password ] || (umask 077 && openssl rand -hex 16 | tr -d '\r' > .demo/coder-password)
# On every run, since each run's port-forward has a new port, and the CLI would send its saved session to the old one.
if curl -sf "$url/api/v2/users/first" > /dev/null; then
  token=$(printf '{"email": "alice@example.com", "password": "%s"}' "$(cat .demo/coder-password)" |
    curl -sf -H 'Content-Type: application/json' -d @- "$url/api/v2/users/login" | jq -b -r .session_token) ||
    { echo "Coder refused alice's password in .demo/coder-password" >&2; exit 1; }
  # On stdin, the token stays out of the process list; with stdout elsewhere, login opens no browser.
  printf '%s\n' "$token" | "$coder" login "$url" >/dev/null
else
  CODER_FIRST_USER_PASSWORD=$(cat .demo/coder-password) "$coder" login "$url" --first-user-username alice \
    --first-user-email alice@example.com --first-user-full-name Alice --first-user-trial=false
fi
alice_id=$("$coder" users show alice -o json | jq -b -e -r .id)
# A key works only at the gateway in the namespace that issued it, so a run for another namespace issues another.
issuer=$(kubectl -n agents get secret "l8s-key-$alice_id" -o jsonpath='{.metadata.annotations.l8s\.lemonade-server\.ai/namespace}' 2>/dev/null || true)
if [ "$issuer" != "$namespace" ]; then
  if [ -n "$issuer" ] && kubectl get namespace "$issuer" >/dev/null 2>&1; then
    # Its Session may be gone already: expired, closed by hand, or closed by a run that stopped before the new key.
    old=$(kubectl -n agents get secret "l8s-key-$alice_id" -o jsonpath='{.data.key}' | base64 -d | sha256sum | cut -d' ' -f1)
    session=$(kubectl -n "$issuer" get sessions.l8s.lemonade-server.ai "$old" --ignore-not-found -o name)
    if [ -n "$session" ]; then
      "$l8s" -n "$issuer" key close --as l8s-demo --as-group l8s:operators "$old"
    else
      echo "The old key's Session in $issuer was already gone"
    fi
  fi
  key=$("$l8s" -n "$namespace" key create --as l8s-demo --as-group l8s:operators --user alice --expires 30d)
  kubectl -n agents delete secret "l8s-key-$alice_id" --ignore-not-found
  printf '%s' "$key" | jq -R -b --arg name "l8s-key-$alice_id" --arg namespace "$namespace" '{apiVersion: "v1", kind: "Secret",
    metadata: {name: $name, annotations: {"l8s.lemonade-server.ai/namespace": $namespace}}, stringData: {key: .}}' | kubectl -n agents create -f -
fi
"$coder" templates push claude-code -d deploy/coder/template --variable image="$workspace_image" \
  --variable model="$(jq -b -r .model <<< "$engine")" --variable context_tokens="$(jq -b -r .ctxSize <<< "$engine")" \
  --variable max_output_tokens="$(jq -b -r '[.ctxSize / 8, 8192] | min | floor' <<< "$engine")" --variable gateway="$gateway_url" --yes

echo "== alice's workspace, demo"
if "$coder" show demo >/dev/null 2>&1; then
  "$coder" update demo --yes --use-parameter-defaults
else
  "$coder" create --template claude-code demo --yes --use-parameter-defaults
fi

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

echo "== demo's agent's answer through the gateway, and what the workspace reaches"
"$coder" ssh demo -- sh -s < "$workspace/check.sh"
gateway=$("$coder" ssh demo -- "curl -s -m 5 --cacert /etc/l8s/ca.crt -o /dev/null -w '%{http_code}' $gateway_url/readyz || true")
internet=$("$coder" ssh demo -- "curl -s -m 5 -o /dev/null -w '%{http_code}' https://github.com || true")
direct=
for lemonade in $(kubectl -n "$namespace" get pod -l "$selector" -o jsonpath='{.items[*].status.podIP}'); do
  direct="${direct:+$direct }$("$coder" ssh demo -- "curl -s -m 5 -o /dev/null -w '%{http_code}' http://$lemonade:13305/live || true")"
done
echo "From the workspace, the gateway answers $gateway, the internet $internet, and Lemonade's pods $direct, where 000 is no answer."
[ "$gateway" = 200 ] && [ "$internet" = 000 ] && [ -n "$direct" ] && [ -z "$(tr -d ' ' <<< "${direct//000/}")" ] || exit 1

cat <<EOF

The demo runs. Coder's dashboard is at $url, through a port-forward in the background:
sign in as alice@example.com, with the password in .demo/coder-password, and open the workspace demo.
From this terminal: CODER_CONFIG_DIR=.demo/coder-config CODER_USE_KEYRING=false $coder ssh -t demo -- claude
EOF
