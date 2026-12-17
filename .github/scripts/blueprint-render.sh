#!/usr/bin/env bash
# Render every blueprint folder as its playbook installs it, after the playbook's own download step. The playbooks
# apply with kubectl -n, since kustomize sets no namespace on what helmCharts renders, so an object naming another
# namespace, or a cluster-wide object, which would reach past the blueprint's namespace, fails the check. So does a
# container other than the key sidecar that mounts or reads the l8s-key Secret, a NetworkPolicy that opens egress to
# addresses, a secret in a playbook command's arguments, and an object Kubernetes's schema refuses.
set -euo pipefail

kubeconform=$(grep -om1 'ghcr.io/yannh/kubeconform:[^ ]*' .github/pins/Dockerfile)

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
  blocks=$(mktemp -d)
  bash "$(dirname "$0")/blueprint-blocks.sh" "$name" "$blocks"
  # A secret in a command's arguments shows in ps and /proc to everyone on the host.
  leaks=$(grep -hE -- '--arg (password|key|token) |Bearer \$' "$blocks"/*-bash/*.sh || true)
  if [ -n "$leaks" ]; then
    echo "::error::$playbook puts a secret in a command's arguments, where other users on the host can read it: $leaks"
    status=1
  fi
  # A folder of its own manifests, with no Helm chart, has nothing to download.
  if grep -rqx 'helmCharts:' --include=kustomization.yaml "$folder"; then
    download=$(grep -l '^helm pull ' "$blocks"/install-bash/*.sh | head -n 1) ||
      { echo "::error::$playbook has no Install it step that downloads the chart with helm pull"; status=1; continue; }
    # A reader's shell may run on past a failed command, so the checksum's failure must stop the unpack by itself.
    if grep -vqE 'sha256sum -c\)? &&' < <(grep -h 'sha256sum -c' "$download"); then
      echo "::error::$playbook unpacks its chart even when the checksum fails, in a shell without errexit: join them with &&"
      status=1
    fi
    # Docker Hub and ghcr.io refuse a pull now and then.
    for attempt in 1 2 3; do
      bash -euo pipefail "$download" && break
      [ "$attempt" -lt 3 ] || { echo "::error::$playbook's download step failed 3 times"; exit 1; }
      sleep 10
    done
  fi
  out=$(kubectl kustomize --enable-helm "$folder")
  others=$(yq ea -N "select((.metadata.namespace != null and .metadata.namespace != \"$namespace\") or (.kind as \$k | $cluster_wide | any_c(. == \$k))) | .kind + \"/\" + .metadata.name" <<< "$out")
  if [ -n "$others" ]; then
    echo "::error::$name renders objects outside its namespace, $namespace: $others"
    status=1
  fi
  holders=$(yq ea -o=json -I=0 '.' <<< "$out" | jq -r '
    (.spec.template.spec // .spec.jobTemplate.spec.template.spec // empty) as $pod
    | [$pod.volumes[]? | select(.secret.secretName == "l8s-key") | .name] as $volumes
    | ($pod.containers + ($pod.initContainers // []))[] | select(.name != "l8s-key")
    | select(any(.volumeMounts[]?; .name as $v | $volumes | index($v)) or any(.env[]?; .valueFrom.secretKeyRef.name == "l8s-key")
      or any(.envFrom[]?; .secretRef.name == "l8s-key")) | .name')
  if [ -n "$holders" ]; then
    echo "::error::$name gives the key to containers other than the key sidecar: $holders"
    status=1
  fi
  # The internet opens only through l8s connect --internet, which refuses a namespace whose key has tags.
  openers=$(yq ea -N 'select(.kind == "NetworkPolicy" and ([.spec.egress[]?.to[]? | select(has("ipBlock"))] | length > 0)) | .metadata.name' <<< "$out")
  if [ -n "$openers" ]; then
    echo "::error::$name renders NetworkPolicies that open egress to addresses, which l8s connect --internet gives where it's allowed: $openers"
    status=1
  fi
  docker run --rm -i "$kubeconform" -strict -summary -kubernetes-version 1.36.0 - <<< "$out" || status=1
  echo "$name: $(yq ea -N '.kind' <<< "$out" | sort | uniq -c | awk '{printf "%s %s, ", $1, $2}')in $namespace"
done
exit "$status"
