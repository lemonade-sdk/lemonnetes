FROM docker.io/library/debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
# Packages come from one moment of Debian's snapshot archive, so a rebuild installs the same versions.
RUN sed -i -E 's|^URIs: http://deb.debian.org/(debian(-security)?)$|URIs: http://snapshot.debian.org/archive/\1/20261216T000000Z|' \
      /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot
# apt's lists in a cache, and the logs and ldconfig cache an install writes in tmpfs, so a rebuild matches byte for byte.
RUN --mount=type=cache,target=/var/lib/apt/lists,sharing=locked --mount=type=tmpfs,target=/var/log \
    --mount=type=tmpfs,target=/var/cache/ldconfig \
    apt-get update \
  && apt-get upgrade -y \
  && apt-get install -y --no-install-recommends ca-certificates curl jq
RUN useradd --uid 1000 --user-group --create-home --shell /bin/bash coder
# The template's init container copies its mode's file and codex.toml from here, and the shell's startup files from
# /etc/skel, as the agents' image ships them.
RUN mkdir /etc/claude-code && echo '{}' | tee /etc/claude-code/ask.json > /etc/claude-code/agentic.json \
  && touch /etc/claude-code/codex.toml \
  && echo '. "$HOME/.profile"' > /etc/skel/.bash_profile
USER 1000:1000
WORKDIR /home/coder
