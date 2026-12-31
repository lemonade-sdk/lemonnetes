#!/usr/bin/env bash
# Packages the chart, from the repository's root, with the build job's images, l8s-gateway:ci and l8s-lemonade:ci,
# pinned in its values.yaml, as the release pins its own; ARGS go to helm package. A Windows checkout's CRLF stays.
set -euo pipefail

values=deploy/chart/lemonnetes/values.yaml
# The gateway's image is the one empty image in values.yaml's gateway block, up to the next top-level key.
gateway='/^gateway:/,/^[a-zA-Z]/'
[ "$(tr -d '\r' < "$values" | sed -n "$gateway p" | grep -c '^  image: ""$')" = 1 ]
[ "$(tr -d '\r' < "$values" | grep -c '^slimImage: ""$')" = 1 ]
sed -i -e "$gateway"' s|^  image: ""\(\r\?\)$|  image: l8s-gateway:ci\1|' -e 's|^slimImage: ""\(\r\?\)$|slimImage: l8s-lemonade:ci\1|' "$values"
helm package deploy/chart/lemonnetes "$@"
