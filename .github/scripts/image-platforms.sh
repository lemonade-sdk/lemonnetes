#!/usr/bin/env bash
# Fails unless every image a rendered chart runs has a linux/arm64 build, which a Mac's Rancher Desktop pulls on Apple
# silicon, and a linux/amd64 one. It reads the rendered manifests on standard input, and each image by digest when the
# chart pins one, with skopeo, signed in as skopeo login left it.
#
#   helm template lemonade CHART --set-json 'devices={"amd.com/gpu":0}' --set backend=cpu ... |
#     bash .github/scripts/image-platforms.sh [--tls-verify=false] [--rewrite FROM=TO]...
#
# --rewrite reads an image whose name starts with FROM at TO in its place, such as a release's own images from a
# registry of the job's own before they reach ghcr.io; --tls-verify=false applies to those alone.
set -euo pipefail

inspect=(--retry-times 3)
rewritten=()
rewrites=()
while [ $# -gt 0 ]; do
  case $1 in
    --tls-verify=false) rewritten+=(--tls-verify=false); shift ;;
    --rewrite) rewrites+=("${2:?--rewrite takes FROM=TO}"); shift 2 ;;
    *) echo "unknown flag: $1" >&2; exit 2 ;;
  esac
done

mapfile -t images < <(sed -nE 's/^[[:space:]-]*image:[[:space:]]*"?([^"[:space:]]+)"?[[:space:]]*$/\1/p' | sort -u)
[ "${#images[@]}" -gt 0 ] || { echo "::error::The rendered chart runs no image"; exit 1; }
failed=0
for image in "${images[@]}"; do
  ref=$image
  options=("${inspect[@]}")
  for rule in "${rewrites[@]}"; do
    from=${rule%%=*}
    if [[ $ref == "$from"* ]]; then
      ref=${rule#*=}${ref#"$from"}
      options+=("${rewritten[@]}")
    fi
  done
  # skopeo takes a tag or a digest, not both: the digest, which is what the cluster pulls.
  if [[ $ref == *@sha256:* ]]; then
    repo=${ref%%@*}
    last=${repo##*/}
    [[ $last != *:* ]] || repo=${repo%:*}
    ref=$repo@${ref#*@}
  fi
  raw=$(skopeo inspect "${options[@]}" --raw "docker://$ref")
  if jq -e '.manifests' <<< "$raw" > /dev/null; then
    platforms=$(jq -r '[.manifests[].platform | select(. != null) | "\(.os)/\(.architecture)"] | unique | join(" ")' <<< "$raw")
  else
    platforms=$(skopeo inspect "${options[@]}" --config "docker://$ref" | jq -r '"\(.os)/\(.architecture)"')
  fi
  echo "$image: $platforms"
  for want in linux/arm64 linux/amd64; do
    if [[ " $platforms " != *" $want "* ]]; then
      echo "::error::$image has no $want build, only $platforms"
      failed=1
    fi
  done
done
exit "$failed"
