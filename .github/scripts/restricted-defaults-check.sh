#!/usr/bin/env bash
# A pod that sets no securityContext, in a blueprint's namespace, gets restricted-defaults.yaml's settings, and runs as
# uid and gid 1000, though busybox's image names no user 1000.
set -euo pipefail

namespace=${1:?usage: restricted-defaults-check.sh NAMESPACE}
busybox=$(grep -om1 'docker.io/library/busybox:[^ ]*' "$(dirname "$0")/../pins/Dockerfile")
pod=l8s-restricted-defaults-check

kubectl -n "$namespace" delete pod "$pod" --ignore-not-found --wait
kubectl -n "$namespace" run "$pod" --image "$busybox" --restart Never --command -- id
kubectl -n "$namespace" wait --for jsonpath='{.status.phase}'=Succeeded "pod/$pod" --timeout 180s
kubectl -n "$namespace" get pod "$pod" -o json | jq -e '.spec.securityContext as $p | .spec.containers[0].securityContext as $c
  | $p.runAsNonRoot == true and $p.runAsUser == 1000 and $p.runAsGroup == 1000 and $p.seccompProfile.type == "RuntimeDefault"
  and $c.allowPrivilegeEscalation == false and $c.capabilities.drop == ["ALL"]' >/dev/null ||
  { echo "the pod didn't get restricted-defaults.yaml's settings:"; kubectl -n "$namespace" get pod "$pod" -o json | jq '.spec | {securityContext, c: .containers[0].securityContext}'; exit 1; }
id=$(kubectl -n "$namespace" logs "$pod")
kubectl -n "$namespace" delete pod "$pod" --wait
[ "$id" = "uid=1000 gid=1000 groups=1000" ] || { echo "the pod runs as $id, not uid and gid 1000"; exit 1; }
echo "a pod that sets no securityContext gets restricted-defaults.yaml's settings, and runs as $id"
