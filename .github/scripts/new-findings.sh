#!/usr/bin/env bash
# Fails on each HIGH or CRITICAL vulnerability with a fix, outside trivyignore.yaml, that Trivy finds in IMAGE and not
# in BASE, a vulnerability and package BASE lacks, and annotates each. Without BASE, on every one. IMAGE and BASE are
# image references, or paths of image archives or OCI layouts. Both scans share one Trivy database, so a disclosure
# that reaches both fails neither. With FINDINGS set, it writes the findings there as JSON, and prints them without
# annotating them.
set -euo pipefail

usage='usage: new-findings.sh IMAGE [BASE]'
image=${1:?$usage}
base=${2:-}
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
trivy=$(grep -om1 'docker.io/aquasec/trivy:[^ ]*' "$repo/.github/pins/Dockerfile")
cache=${RUNNER_TEMP:-/tmp}/trivy-cache
mkdir -p "$cache"

findings() {
  local source=("$1") mount=() name=$1
  if [ -e "$1" ]; then
    name=${1##*/}
    source=(--input /image)
    mount=(-v "$(realpath "$1"):/image:ro")
  fi
  docker run --rm "${mount[@]}" -v "$cache:/root/.cache/trivy" -v "$repo/.github/trivyignore.yaml:/trivyignore.yaml:ro" "$trivy" \
    image --quiet --scanners vuln --severity HIGH,CRITICAL --ignore-unfixed --ignorefile /trivyignore.yaml --format json \
    "${@:2}" "${source[@]}" |
    jq -c --arg image "$name" '[.Results[]? | .Target as $target | .Vulnerabilities[]? | {image: $image, id: .VulnerabilityID,
      package: .PkgName, installed: .InstalledVersion, fixed: .FixedVersion, target: $target, title: .Title}]'
}

found=$(findings "$image")
known='[]'
[ -z "$base" ] || known=$(findings "$base" --skip-db-update)
# A file, since an image with hundreds of findings is past the 128 KiB a command's argument can be.
new=$(jq -c --slurpfile known <(printf '%s' "$known") '[.[] | select([.id, .package] as $key | all($known[0][]; [.id, .package] != $key))]' <<< "$found")
[ -z "${FINDINGS:-}" ] || printf '%s\n' "$new" > "$FINDINGS"
# With FINDINGS, they're the caller's to list, and the step's 10 error annotations stay free for its own failure.
jq -r --arg findings "${FINDINGS:-}" '.[] | "\(.id) in \(.package) \(.installed)" as $title
  | (if $findings == "" then "::error title=\($title)::" else "\($title): " end) + "\(.image): \(.target), fixed in \(.fixed). \(.title)"' <<< "$new"
echo "$image: $(jq length <<< "$found") HIGH or CRITICAL with a fix outside trivyignore.yaml, $(jq length <<< "$new") of them${base:+ not in $base}"
[ "$new" = '[]' ]
