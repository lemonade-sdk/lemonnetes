#!/usr/bin/env bash
# Prints what l8s install and K3s change on a Linux host, for a diff before l8s install and after l8s uninstall: the
# kernel settings the kubelet sets, the sysctl.d files, the systemd units, K3s's commands, the files K3s and l8s keep
# under /etc/rancher, /var/lib/rancher, and /var/lib/kubelet, and K3s's network links.
set -euo pipefail

sysctl kernel.panic kernel.panic_on_oops vm.overcommit_memory vm.panic_on_oom kernel.keys.root_maxkeys kernel.keys.root_maxbytes
ls -1 /etc/sysctl.d
ls -1 /etc/systemd/system
find /usr/local/bin -maxdepth 1 \( -name 'k3s*' -o -name kubectl -o -name crictl -o -name ctr \) | sort
for dir in /etc/rancher /var/lib/rancher /var/lib/kubelet; do
  [ ! -d "$dir" ] || sudo find "$dir" -mindepth 1 -not -type d
done | sort
ip -o link show | awk -F': ' '{print $2}' | grep -E '^(cni0|flannel|kube-ipvs0)' || true
