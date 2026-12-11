# The workspace: docker build -t l8s-workspace deploy/coder/workspace
# Its tools without Claude Code and Codex, as CI checks them: docker build --target tools deploy/coder/workspace
FROM docker.io/helmunittest/helm-unittest:4.3.2-1.3.0@sha256:417b0cd795f7448a0489d4434997b032074a8c89268abc35f37a334621dd224e AS unittest

FROM docker.io/library/debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS tools
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
# Packages come from the Debian snapshot the base image was built from, at the address its sources name in a
# comment, so a rebuild installs the same versions. That's HTTP, since the image has no CA certificates yet, and
# apt checks the snapshot's signature.
RUN sed -i '/^# http:\/\/snapshot/{s/^# /URIs: /;n;d}' /etc/apt/sources.list.d/debian.sources \
  && echo 'Acquire::Check-Valid-Until "false"; Acquire::Retries "5";' > /etc/apt/apt.conf.d/snapshot
RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates curl git procps python3 python3-pytest \
  && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL -o /tmp/helm.tgz https://get.helm.sh/helm-v4.3.2-linux-amd64.tar.gz \
  && echo "d1c0278d46beab79582d7e50f5b3dc206944ba8e577cde618513fd07daa53983  /tmp/helm.tgz" | sha256sum -c - \
  && tar -xzf /tmp/helm.tgz -C /usr/local/bin --strip-components=1 linux-amd64/helm \
  && rm /tmp/helm.tgz
RUN curl -fsSL -o /tmp/typos.tgz https://github.com/crate-ci/typos/releases/download/v1.52.2/typos-v1.52.2-x86_64-unknown-linux-musl.tar.gz \
  && echo "3b13d1291281d39d01822e54035636487a7a0f228e70097899b1e33aeb0e7e93  /tmp/typos.tgz" | sha256sum -c - \
  && tar -xzf /tmp/typos.tgz -C /usr/local/bin ./typos \
  && rm /tmp/typos.tgz
# Outside the home folder, which the workspace's volume covers.
ENV HELM_PLUGINS=/usr/local/share/helm/plugins
COPY --from=unittest /usr/local/share/helm/plugins/unittest/plugin.yaml /usr/local/share/helm/plugins/unittest/LICENSE \
  /usr/local/share/helm/plugins/unittest/untt-linux-amd64 /usr/local/share/helm/plugins/unittest/
RUN useradd --uid 1000 --user-group --create-home --shell /bin/bash coder
USER 1000:1000
WORKDIR /home/coder

FROM tools
USER 0:0
RUN curl -fsSL -o /tmp/claude.tgz https://registry.npmjs.org/@anthropic-ai/claude-code-linux-x64/-/claude-code-linux-x64-2.1.334.tgz \
  && echo "7c9da03e96071b6ae1e235cd284e38ac88560270ad0edc3aeaf53eeb2e124511  /tmp/claude.tgz" | sha256sum -c - \
  && tar -xzf /tmp/claude.tgz -C /usr/local/bin --strip-components=1 package/claude \
  && rm /tmp/claude.tgz
# Root's, so the agent can't widen its own permissions; agentic.json applies only when the template passes it.
COPY managed-settings.json agentic.json mcp-headers.sh /etc/claude-code/
# Codex's Linux build from npm, in its package's layout, which it finds its ripgrep and bubblewrap by; without
# its voice libraries.
RUN curl -fsSL -o /tmp/codex.tgz https://registry.npmjs.org/@openai/codex/-/codex-0.177.1-linux-x64.tgz \
  && echo "26b4b7fdce1219ec28debee321fa1472d18272c08a2ca1c8d041f81dd9c23eb1  /tmp/codex.tgz" | sha256sum -c - \
  && mkdir /usr/local/lib/codex \
  && tar -xzf /tmp/codex.tgz -C /usr/local/lib/codex --strip-components=3 --exclude='*/voice/*' package/vendor/x86_64-unknown-linux-musl \
  && ln -s /usr/local/lib/codex/bin/codex /usr/local/bin/codex \
  && rm /tmp/codex.tgz
# Codex's settings for the whole workspace, which the template writes beside the gateway's CA.
RUN mkdir /etc/codex && ln -s /etc/l8s/codex.toml /etc/codex/config.toml
USER 1000:1000
