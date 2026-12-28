#!/usr/bin/env bash
# Checks the manifests on stdin against Kubernetes VERSION's schemas and the CRDs catalog's, each pinned to a commit.
# The schemas they name download first, a failed or stalled transfer tried again, and kubeconform runs offline on them.
# SKIP lists kinds, comma-separated, that none has. Lemonnetes's own kinds' schemas come from its CRDs.
set -euo pipefail

usage='usage: kubeconform.sh VERSION [SKIP] < MANIFESTS'
version=${1:?$usage}
skip=${2:-}
raw=https://raw.githubusercontent.com
kubernetes=yannh/kubernetes-json-schema/d1c4696e4196b30341bd6831f1eaead0585ce936
crds=datreeio/CRDs-catalog/b50f3fbc45169a14b6d2d3f767b32fd96ef4a3fa
manifests=$(cat)
schemas=$(mktemp -d)
trap 'rm -rf "$schemas"' EXIT
mkdir "$schemas/l8s"
# shellcheck disable=SC2016 # yq's own $v
docker run --rm -i "$(grep -om1 'docker.io/mikefarah/yq:[^ ]*' .github/pins/Dockerfile)" -N \
  '.spec.versions[] as $v | (.spec.names.kind | downcase) + "_" + $v.name + " " + ($v.schema.openAPIV3Schema | @json)' \
  < "$(dirname "$0")/../../deploy/chart/lemonnetes/crds/l8s.yaml" | while read -r name schema; do echo "$schema" > "$schemas/l8s/$name.json"; done
docker run --rm -i "$(grep -om1 'docker.io/mikefarah/yq:[^ ]*' .github/pins/Dockerfile)" -N 'select(.kind) | .apiVersion + " " + .kind' <<< "$manifests" |
  sort -u | while read -r api kind; do
    [[ ",$skip," != *",$kind,"* ]] && [[ $api != l8s.lemonade-server.ai/* ]] || continue
    # The paths kubeconform builds from the locations below: the kind in lower case, and the group's first label.
    group=${api%%/*}
    suffix=${group%%.*}
    [[ $api != */* ]] || suffix+=-${api#*/}
    kind=${kind,,}
    for path in "$kubernetes/v$version-standalone-strict/$kind-${suffix,,}.json" "$crds/$group/${kind}_${api##*/}.json"; do
      code=$(curl -sSL --retry 5 --retry-all-errors --connect-timeout 20 --speed-limit 1024 --speed-time 20 --create-dirs \
        -o "$schemas/$path" -w '%{http_code}' "$raw/$path")
      [ "$code" != 200 ] || break
      rm "$schemas/$path"
      [ "$code" = 404 ] || { echo "::error::$raw/$path answered HTTP $code"; exit 1; }
    done
  done
docker run --rm -i --network none -v "$schemas:/schemas:ro" "$(grep -om1 'ghcr.io/yannh/kubeconform:[^ ]*' .github/pins/Dockerfile)" \
  -strict -summary -kubernetes-version "$version" -skip "$skip" \
  -schema-location "/schemas/$kubernetes/{{.NormalizedKubernetesVersion}}-standalone{{.StrictSuffix}}/{{.ResourceKind}}{{.KindSuffix}}.json" \
  -schema-location "/schemas/$crds/{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json" \
  -schema-location '/schemas/l8s/{{.ResourceKind}}_{{.ResourceAPIVersion}}.json' - <<< "$manifests"
