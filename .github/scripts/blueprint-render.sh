#!/usr/bin/env bash
# Render every blueprint folder as its playbook installs it, after the playbook's own download step. The playbooks
# apply with kubectl -n, since kustomize sets no namespace on what helmCharts renders, so an object naming another
# namespace, or a cluster-wide object, which would reach past the blueprint's namespace, fails the check.
set -euo pipefail

# The kinds Kubernetes keeps outside namespaces that a chart might render.
cluster_wide='["Namespace", "ClusterRole", "ClusterRoleBinding", "CustomResourceDefinition", "StorageClass", "PriorityClass",
  "PersistentVolume", "IngressClass", "RuntimeClass", "MutatingWebhookConfiguration", "ValidatingWebhookConfiguration",
  "MutatingAdmissionPolicy", "MutatingAdmissionPolicyBinding", "ValidatingAdmissionPolicy", "ValidatingAdmissionPolicyBinding",
  "APIService", "GatewayClass"]'
status=0
for folder in deploy/blueprints/*/; do
  name=$(basename "$folder")
  # Shared pieces, such as the key sidecar, are kustomize components, with no playbook of their own.
  [ -f "$folder/kustomization.yaml" ] && [ "$(yq '.kind' "$folder/kustomization.yaml")" != Component ] || continue
  playbook=docs/playbooks/blueprints/$name.md
  namespace=$(yq '.namespace' "$folder/kustomization.yaml")
  download=
  for step in 1 2 3 4 5 6 7 8 9; do
    block=$(bash "$(dirname "$0")/playbook-step.sh" "$playbook" "## Install it" "$step")
    if grep -q '^helm pull ' <<< "$block"; then
      download=$block
      break
    fi
  done
  [ -n "$download" ] || { echo "::error::$playbook has no Install it step that downloads the chart with helm pull"; status=1; continue; }
  bash -euo pipefail -c "$download"
  out=$(kubectl kustomize --enable-helm "$folder")
  others=$(yq ea -N "select((.metadata.namespace != null and .metadata.namespace != \"$namespace\") or (.kind as \$k | $cluster_wide | any_c(. == \$k))) | .kind + \"/\" + .metadata.name" <<< "$out")
  if [ -n "$others" ]; then
    echo "::error::$name renders objects outside its namespace, $namespace: $others"
    status=1
  fi
  echo "$name: $(yq ea -N '.kind' <<< "$out" | sort | uniq -c | awk '{printf "%s %s, ", $1, $2}')in $namespace"
done
exit "$status"
