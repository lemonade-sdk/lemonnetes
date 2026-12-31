#!/usr/bin/env bash
# shellcheck disable=SC2034 # install-mac.sh and mac-e2e.sh source this, and read these.
# The images the latest release's chart pins by digest. install-mac.sh and mac-e2e.sh install this clone's chart with
# them where its Chart.yaml names the same version, so a clone's fixes to the chart, such as trustedCAs, run without
# an image built here. The release's pull request that points Homebrew and Scoop at it writes this file, with
# package-manifests.py, from .github/packaging/released-images.sh; edit it only to match a release's.
released_version=0.1.0-alpha.1
released_gateway=ghcr.io/lemonade-sdk/l8s-gateway:0.1.0-alpha.1@sha256:6657ddd65a6c0e9f083af4c7b4746e411a2fc06ab6474051efb0d3932113e246
released_lemonade=ghcr.io/lemonade-sdk/l8s-lemonade:0.1.0-alpha.1@sha256:d5b599411df9c94ef8794d49a6e84f24fa7b22e30e7e5b91313bdedd80059e34
