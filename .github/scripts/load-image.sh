#!/usr/bin/env bash
# Loads the build job's images, l8s-NAME:ci from $RUNNER_TEMP/build/NAME.tar, into Docker and into the container runtime
# of a cluster that cluster.sh started, or with k3d, of the cluster K3D_CLUSTER names, l8s by default. With --image, it
# loads an image Docker already has, such as one demo.sh built.
set -euo pipefail

flavor=${1:?usage: load-image.sh k3s|kind|k0s|minikube|rke2|kubeadm|k3d NAME... or --image IMAGE}
shift
if [ "${1:-}" = --image ]; then
  images=("${2:?usage: load-image.sh FLAVOR --image IMAGE}")
else
  images=()
  for name in "${@:?usage: load-image.sh FLAVOR NAME...}"; do
    docker load -i "$RUNNER_TEMP/build/$name.tar"
    images+=("l8s-$name:ci")
  done
fi
for image in "${images[@]}"; do
  case "$flavor" in
    k3s) docker save "$image" | sudo k3s ctr images import - ;;
    kind) kind load docker-image "$image" --name l8s ;;
    k0s) docker save "$image" | docker exec -i k0s k0s ctr images import - ;;
    minikube) minikube image load "$image" ;;
    rke2)
      docker save "$image" |
        sudo /var/lib/rancher/rke2/bin/ctr --address /run/k3s/containerd/containerd.sock -n k8s.io images import -
      ;;
    kubeadm) docker save "$image" | sudo ctr -n k8s.io images import - ;;
    k3d)
      # Into each node in turn, on a stream of its own, and checked there: k3d's import through its tools node has
      # reported success with the image on no node, and its direct mode, one stream shared by the nodes, has failed on all.
      cluster=${K3D_CLUSTER:-l8s}
      for node in $(k3d node list --no-headers | awk -v cluster="$cluster" '$3 == cluster && ($2 == "server" || $2 == "agent") { print $1 }'); do
        for attempt in 1 2 3; do
          if docker save "$image" | docker exec -i "$node" ctr -n k8s.io images import - >/dev/null &&
            docker exec "$node" crictl inspecti "$image" >/dev/null; then
            break
          fi
          [ "$attempt" -lt 3 ] || { echo "load-image.sh: $image isn't on $node after 3 imports" >&2; exit 1; }
          echo "load-image.sh: importing $image into $node failed; trying again" >&2
        done
      done
      ;;
    *)
      echo "unknown flavor: $flavor" >&2
      exit 2
      ;;
  esac
done
