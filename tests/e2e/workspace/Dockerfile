FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
# Packages come from a Debian snapshot, so a rebuild installs the same versions: this one, with the security updates
# since the base image's, or the base image's, whichever is later. Bump the date for later updates.
RUN snapshot=$(printf '%s\n' 20261216T000000Z "$(sed -n 's|^# http://snapshot.debian.org/archive/debian/||p' /etc/apt/sources.list.d/debian.sources)" | sort | tail -n 1) \
  && sed -i -E "/^# http:\/\/snapshot/{s/^# /URIs: /;s|/[0-9]{8}T[0-9]{6}Z\$|/$snapshot|;n;d}" /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot
RUN apt-get update \
  && apt-get upgrade -y \
  && apt-get install -y --no-install-recommends ca-certificates curl jq \
  && rm -rf /var/lib/apt/lists/*
RUN useradd --uid 1000 --user-group --create-home --shell /bin/bash coder
# The template's init container copies its mode's file from here, and the shell's startup files from /etc/skel, as the
# Claude Code image ships them.
RUN mkdir /etc/claude-code && echo '{}' | tee /etc/claude-code/ask.json > /etc/claude-code/agentic.json \
  && echo '. "$HOME/.profile"' > /etc/skel/.bash_profile
USER 1000:1000
WORKDIR /home/coder
