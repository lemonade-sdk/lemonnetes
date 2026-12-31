#!/usr/bin/env bash
# shellcheck disable=SC2034 # install-mac.sh and mac-e2e.sh source this, and read these.
# The images the latest release's chart pins by digest. install-mac.sh and mac-e2e.sh install this clone's chart with
# them where its Chart.yaml names the same version, so a clone's fixes to the chart, such as trustedCAs, run without
# an image built here. The release's pull request that points Homebrew and Scoop at it writes this file, with
# package-manifests.py, from .github/packaging/released-images.sh; edit it only to match a release's.
released_version=$version
released_gateway=ghcr.io/lemonade-sdk/l8s-gateway:$version@$gateway_digest
released_lemonade=ghcr.io/lemonade-sdk/l8s-lemonade:$version@$lemonade_digest
