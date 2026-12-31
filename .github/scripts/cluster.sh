#!/usr/bin/env bash
# Start a cluster with a default storage class and a network plugin that enforces NetworkPolicy: one
# node, or with k3d, a server and two agents. Outside GitHub Actions, it keeps its files in a new
# temporary directory and prints the variables to use it. kind, minikube, and k3d run on a Docker
# network docker-network.sh makes, and K3s and k3d take l8s install's networks and hardening.
set -euo pipefail

flavor=${1:?usage: cluster.sh k3s|kind|k0s|minikube|rke2|kubeadm|k3d}
pin() { grep -om1 "$1[^ ]*" "$(dirname "$0")/../pins/Dockerfile"; }
# The CLI's constant named $1, so K3s here is the one l8s install installs.
cli_pin() { tr -d '\r\n' < "$(dirname "$0")/../../crates/cli/src/host/k3s.rs" | grep -o "const $1: &str = *\"[^\"]*\"" | cut -d'"' -f2; }
# The files the CLI embeds for K3s: its flags, one a line, the API server's audit policy and admission
# configuration, and the kernel settings the kubelet checks.
k3s=$(dirname "$0")/../../crates/cli/src/host/k3s
# Where the API server reads the file its flag $1 names.
k3s_file() { sed -n "s#^--kube-apiserver-arg=$1=##p" "$k3s/server.args"; }
kernel_settings() {
  if [ "${GITHUB_ACTIONS:-}" = true ]; then
    sudo sysctl -q -p "$k3s/90-kubelet.conf"
    return
  fi
  while IFS='=' read -r key value; do
    if [ "$(sysctl -n "$key")" != "$value" ]; then
      echo "cluster.sh: the kubelet checks $key=$value; set its settings with sudo sysctl -p $k3s/90-kubelet.conf" >&2
      exit 2
    fi
  done < "$k3s/90-kubelet.conf"
}
if [ "${GITHUB_ACTIONS:-}" = true ]; then
  kubeconfig=$HOME/.kube/$flavor.yaml
else
  case "$flavor" in
    k3s | rke2 | kubeadm)
      echo "cluster.sh: $flavor installs system packages and services, so it runs only in CI; kind, k0s, minikube, and k3d run in Docker" >&2
      exit 2
      ;;
  esac
  RUNNER_TEMP=$(mktemp -d)
  kubeconfig=$RUNNER_TEMP/kubeconfig
fi
bin=$RUNNER_TEMP/bin
mkdir -p "$bin" "$(dirname "$kubeconfig")"
export PATH="$bin:$PATH" KUBECONFIG=$kubeconfig
if [ "${GITHUB_ACTIONS:-}" = true ]; then
  echo "$bin" >> "$GITHUB_PATH"
  echo "KUBECONFIG=$kubeconfig" >> "$GITHUB_ENV"
fi

case "$flavor" in
  k3s)
    version=$(cli_pin K3S_VERSION)
    sha256=$(cli_pin K3S_INSTALL_SH_SHA256)
    bash "$(dirname "$0")/fetch.sh" "https://raw.githubusercontent.com/k3s-io/k3s/$version/install.sh" "$sha256" "$RUNNER_TEMP/k3s-install.sh"
    kernel_settings
    sudo install -d -m 700 /var/lib/rancher/k3s/server /var/lib/rancher/k3s/server/logs
    sudo install -m 600 "$k3s/audit.yaml" "$(k3s_file audit-policy-file)"
    sudo install -m 600 "$k3s/psa.yaml" "$(k3s_file admission-control-config-file)"
    CURL_HOME=$(cd "$(dirname "$0")/../curl" && pwd) INSTALL_K3S_VERSION="$version" INSTALL_K3S_SYMLINK=force \
      INSTALL_K3S_EXEC="$(tr '\n' ' ' < "$k3s/server.args")$(tr '\n' ' ' < "$k3s/kubelet.args")$(cli_pin K3S_NETWORKS)" sh "$RUNNER_TEMP/k3s-install.sh"
    (umask 077 && sudo k3s kubectl config view --raw | tee "$kubeconfig" >/dev/null)
    ;;
  kind)
    bash "$(dirname "$0")/fetch.sh" https://github.com/kubernetes-sigs/kind/releases/download/v0.33.0/kind-linux-amd64 \
      aee6151561422756b764a4ae28e7f44cda5af5a9eead3cc9985112b1de8d8e0d "$bin/kind"
    chmod +x "$bin/kind"
    bash "$(dirname "$0")/docker-network.sh" l8s-kind
    KIND_EXPERIMENTAL_DOCKER_NETWORK=l8s-kind kind create cluster --name l8s --wait 5m --retain \
      --image "$(pin kindest/node:)" ${KIND_CONFIG:+--config "$KIND_CONFIG"}
    ;;
  k0s)
    # local-path keeps volumes in /opt/local-path-provisioner, which a user namespace can't ID-map on the container's overlay.
    docker run -d --name k0s --hostname k0s -v /var/lib/k0s -v /var/log/pods -v /opt/local-path-provisioner --tmpfs /run --privileged \
      -p 127.0.0.1::6443 \
      "$(pin docker.io/k0sproject/k0s:)" \
      k0s controller --enable-worker --no-taints
    api=$(docker port k0s 6443/tcp | head -n 1)
    # A docker exec while k0s's entrypoint sets up cgroups makes the entrypoint fail, so wait from outside.
    timeout 300 bash -c "until curl -ks -o /dev/null https://$api/readyz; do sleep 2; done"
    (umask 077 && docker exec k0s k0s kubeconfig admin > "$kubeconfig")
    sed -i "s#server: https://.*#server: https://$api#" "$kubeconfig"
    ;;
  minikube)
    bash "$(dirname "$0")/fetch.sh" https://github.com/kubernetes/minikube/releases/download/v1.39.0/minikube-linux-amd64 \
      b738496da01be06bbaf80c688f57ce25acd3849fbb518155f3a88e03ef555aa4 "$bin/minikube"
    chmod +x "$bin/minikube"
    # minikube's default node, 2 CPUs and a quarter of the runner's memory, is smaller than the whole
    # runner every other flavor uses, so it gets the same.
    # v1.37.0 is the newest minikube v1.39.0 lists; a newer one makes it ask GitHub's rate-limited API.
    # minikube finds the host's address on the network named for its profile.
    bash "$(dirname "$0")/docker-network.sh" minikube
    minikube start --driver=docker --network=minikube --cni=calico --kubernetes-version=v1.37.0 --cpus=max --memory=max --wait=all
    ;;
  rke2)
    bash "$(dirname "$0")/fetch.sh" "https://raw.githubusercontent.com/rancher/rke2/v1.37.4+rke2r1/install.sh" \
      42983c86d1da64a92061d83afb57630cedd69241989f1b0673f3db6c3d92ee6b "$RUNNER_TEMP/rke2-install.sh"
    sudo CURL_HOME="$(cd "$(dirname "$0")/../curl" && pwd)" INSTALL_RKE2_VERSION=v1.37.4+rke2r1 sh "$RUNNER_TEMP/rke2-install.sh"
    # RKE2's control plane requests 2,176 MiB of memory by default, which leaves a 16 GB runner no room to grow Lemonade's.
    sudo install -d -m 755 /etc/rancher/rke2
    printf '%s\n' control-plane-resource-requests: '  - kube-apiserver-memory=256Mi' '  - etcd-memory=128Mi' \
      '  - kube-controller-manager-memory=64Mi' '  - kube-scheduler-memory=32Mi' '  - kube-proxy-memory=32Mi' \
      '  - cloud-controller-manager-memory=32Mi' | sudo tee /etc/rancher/rke2/config.yaml >/dev/null
    sudo systemctl enable --now rke2-server.service
    (umask 077 && sudo cat /etc/rancher/rke2/rke2.yaml | tee "$kubeconfig" >/dev/null)
    ;;
  kubeadm)
    bash "$(dirname "$0")/fetch.sh" https://pkgs.k8s.io/core:/stable:/v1.37/deb/Release.key \
      63eefeef53f8cdf335fea58407ddfc47b2405eefb470f22ea157f7f1c0822f53 "$RUNNER_TEMP/kubernetes.asc"
    sudo install -m 644 "$RUNNER_TEMP/kubernetes.asc" /etc/apt/keyrings/
    echo "deb [signed-by=/etc/apt/keyrings/kubernetes.asc] https://pkgs.k8s.io/core:/stable:/v1.37/deb/ /" |
      sudo tee /etc/apt/sources.list.d/kubernetes.list >/dev/null
    sudo apt-get -o Acquire::Retries=5 update
    sudo apt-get -o Acquire::Retries=5 install -y kubelet=1.37.4-1.1 kubeadm=1.37.4-1.1
    # The runner's containerd comes from Docker's package, whose config disables the CRI plugin.
    containerd config default | sed 's/SystemdCgroup = false/SystemdCgroup = true/' | sudo tee /etc/containerd/config.toml >/dev/null
    sudo systemctl restart containerd
    sudo swapoff -a
    sudo sysctl -w net.ipv4.ip_forward=1
    sudo kubeadm init --kubernetes-version=v1.37.4 --pod-network-cidr=10.244.0.0/16
    (umask 077 && sudo cat /etc/kubernetes/admin.conf | tee "$kubeconfig" >/dev/null)
    kubectl taint nodes --all node-role.kubernetes.io/control-plane-
    bash "$(dirname "$0")/fetch.sh" https://helm.cilium.io/cilium-1.20.5.tgz \
      0c7592eb75179ecf46dd3ec22145916f0164c4401214ea15afb5b230b1d11a21 "$RUNNER_TEMP/cilium.tgz"
    helm install cilium "$RUNNER_TEMP/cilium.tgz" --namespace kube-system \
      --set ipam.mode=kubernetes --set operator.replicas=1 --set "policyCIDRMatchMode={nodes}" --wait --timeout 5m
    ;;
  k3d)
    bash "$(dirname "$0")/fetch.sh" https://github.com/k3d-io/k3d/releases/download/v5.9.0/k3d-linux-amd64 \
      06d8f25bc3a971c4eb29e0ff08429b180402db0f4dec838c9eac427e296800a0 "$bin/k3d"
    chmod +x "$bin/k3d"
    # Each node is a host to the chart. K3s's embedded registry lets each pull images from the others;
    # REGISTRIES_YAML and REGISTRY_CA, when set, add a registry of its own, as a host joining would.
    registry=()
    if [ -n "${REGISTRIES_YAML:-}" ]; then
      registry=(--registry-config "$REGISTRIES_YAML" --volume "$REGISTRY_CA:/etc/rancher/k3s/l8s-registry-ca.crt@all")
    fi
    flags=()
    for flag in $(cat "$k3s/server.args") $(cli_pin K3S_NETWORKS); do
      flags+=(--k3s-arg "$flag@server:0")
    done
    while read -r flag; do
      flags+=(--k3s-arg "$flag@server:0;agents:*")
    done < "$k3s/kubelet.args"
    kernel_settings
    bash "$(dirname "$0")/docker-network.sh" l8s-k3d
    k3d cluster create l8s --agents 2 --network l8s-k3d --wait --timeout 5m \
      --image "$(pin docker.io/rancher/k3s:)" "${flags[@]}" "${registry[@]}" \
      --volume "$(realpath "$k3s/audit.yaml"):$(k3s_file audit-policy-file)@server:0" \
      --volume "$(realpath "$k3s/psa.yaml"):$(k3s_file admission-control-config-file)@server:0"
    ;;
  *)
    echo "unknown flavor: $flavor" >&2
    exit 2
    ;;
esac

timeout 300 bash -c 'until kubectl get nodes | grep -q " Ready"; do sleep 2; done' || { kubectl get nodes -o wide; exit 1; }
# kind's and minikube's nodes cover sysfs files, so runc can't mount sysfs in a pod's user namespace, as the code
# runner's sandboxes and the agents' workspaces have, until the node has a whole sysfs mounted elsewhere
# (kubernetes-sigs/kind issue 3436).
whole_sysfs='mountpoint -q /mnt/sysfs || { mkdir -p /mnt/sysfs && mount -t sysfs -o ro,nosuid,nodev,noexec sysfs /mnt/sysfs; }'
case $flavor in
  kind) for node in $(kind get nodes --name l8s); do docker exec "$node" sh -c "$whole_sysfs"; done ;;
  minikube) for node in $(minikube node list | cut -f1); do minikube ssh -n "$node" -- "sudo sh -c '$whole_sysfs'"; done ;;
esac
# kubectl wait resolves its selector once, and a network plugin may replace the DNS pods it found, as
# Cilium's operator does, so each attempt looks them up again.
{
  timeout 300 bash -c 'until kubectl -n kube-system get pods -l k8s-app=kube-dns -o name | grep -q .; do sleep 2; done' &&
    timeout 300 bash -c 'until kubectl -n kube-system wait --for=condition=Ready pod -l k8s-app=kube-dns --timeout=20s; do sleep 2; done'
} || { echo "cluster DNS isn't ready" >&2; kubectl -n kube-system get pods -o wide; exit 1; }

# k0s, RKE2, and kubeadm ship no default storage class; Rancher's local-path provisioner is the one K3s bundles.
if [ "$flavor" = k0s ] || [ "$flavor" = rke2 ] || [ "$flavor" = kubeadm ]; then
  manifest=$RUNNER_TEMP/local-path-storage.yaml
  bash "$(dirname "$0")/fetch.sh" https://raw.githubusercontent.com/rancher/local-path-provisioner/v0.0.39/deploy/local-path-storage.yaml \
    6e588dc255fea9799e13e5d34336fbd84fe1d9a9700acf61c6dd6138cc754103 "$manifest"
  sed -i -e 's#image: docker.io/rancher/local-path-provisioner:v0.0.39$#&@sha256:1032cd465cdc5be1a30ac0516d19faa853effcb8affba6b5a3d9c71779dc54a7#' \
    -e "s#image: docker.io/library/busybox\$#image: $(pin docker.io/library/busybox:)#" "$manifest"
  kubectl apply -f "$manifest"
  kubectl patch storageclass local-path -p '{"metadata":{"annotations":{"storageclass.kubernetes.io/is-default-class":"true"}}}'
  kubectl -n local-path-storage rollout status deploy/local-path-provisioner --timeout=5m
fi

timeout 120 bash -c "until kubectl get storageclass -o jsonpath='{.items[?(@.metadata.annotations.storageclass\.kubernetes\.io/is-default-class==\"true\")].metadata.name}' | grep -q .; do sleep 2; done" ||
  { echo "no default storage class" >&2; kubectl get storageclass; exit 1; }

# K3s and k3d enforce l8s install's admission: restricted Pod Security where a namespace sets no level,
# and no Service with an external IP.
if [ "$flavor" = k3s ] || [ "$flavor" = k3d ]; then
  refused=$(kubectl run cluster-sh-privileged --image="$(pin docker.io/library/busybox:)" --privileged --restart=Never --dry-run=server -- true 2>&1 || true)
  grep -q 'violates PodSecurity "restricted:latest"' <<< "$refused" ||
    { echo "cluster.sh: a privileged pod in default wasn't refused: $refused" >&2; exit 1; }
  refused=$(kubectl apply --dry-run=server -f - 2>&1 <<EOF || true
apiVersion: v1
kind: Service
metadata: {name: cluster-sh-external-ip, namespace: default}
spec: {ports: [{port: 80}], externalIPs: [192.0.2.10]}
EOF
  )
  grep -q 'Use of external IPs is denied by admission control' <<< "$refused" ||
    { echo "cluster.sh: a Service with an external IP wasn't refused: $refused" >&2; exit 1; }
fi

if [ "${GITHUB_ACTIONS:-}" != true ]; then
  echo "export KUBECONFIG=$kubeconfig"
  echo "export PATH=\"$bin:\$PATH\""
fi
